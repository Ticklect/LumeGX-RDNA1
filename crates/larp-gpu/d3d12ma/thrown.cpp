// A call into a C++ library whose C functions can throw. AMD's FidelityFX
// runtime does when an allocation of its own fails: nothing above the call
// catches it and the process ends. Here the stack is unwound to the call,
// through the library's own destructors, and the caller gets an error code.
// Built with /EHs: /EHsc lets the compiler drop the catch around an extern
// "C" call.

#include <cstdint>
#include <cstring>
#include <exception>
#include <new>

#include <windows.h>

typedef uint32_t (*Call)(void*, void*, const void*);

static void say(const char* text, char* why, size_t room) {
    if (!room) return;
    std::strncpy(why, text, room - 1);
    why[room - 1] = 0;
}

extern "C" uint32_t larp_ffx_call(Call call, void* context, void* description, const void* extra,
                                  uint32_t error, char* why, size_t room) {
    try {
        return call(context, description, extra);
    } catch (const std::exception& e) {
        say(e.what(), why, room);
    } catch (...) {
        say("not a std::exception", why, room);
    }
    return error;
}

// Whether a fault of `code` at `at`, touching `near_to`, is a null pointer
// in `module`'s own code.
extern "C" int larp_ffx_takes_fault(const void* module, uint32_t code, uintptr_t at, uintptr_t near_to) {
    HMODULE in = nullptr;
    return module && code == EXCEPTION_ACCESS_VIOLATION && near_to < 0x10000 &&
           GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                              reinterpret_cast<LPCWSTR>(at), &in) &&
           in == module;
}

static int null_in(const EXCEPTION_POINTERS* e, const void* module, uintptr_t* fault) {
    const EXCEPTION_RECORD* r = e->ExceptionRecord;
    if (r->NumberParameters < 2) return EXCEPTION_CONTINUE_SEARCH;
    uintptr_t at = reinterpret_cast<uintptr_t>(r->ExceptionAddress);
    if (!larp_ffx_takes_fault(module, r->ExceptionCode, at, r->ExceptionInformation[1])) return EXCEPTION_CONTINUE_SEARCH;
    *fault = at;
    return EXCEPTION_EXECUTE_HANDLER;
}

// larp_ffx_call for a creation, which a null pointer in the library's own code
// ends too, with `fault` set (ffx.rs says why there alone).
extern "C" uint32_t larp_ffx_create(Call call, void* context, void* description, const void* module, uint32_t error,
                                    char* why, size_t room, uintptr_t* fault) {
    __try {
        return larp_ffx_call(call, context, description, nullptr, error, why, room);
    } __except (null_in(GetExceptionInformation(), module, fault)) {
        return error;
    }
}

// The same for libraries of any compiler (NGX's core, XeSS, and what stands in
// for them): theirs is an exception MSVC's catch does not see, so it is taken
// by its number, 'msc' or 'GCC'. Every other fault stays one. `thrown` gets
// the number.
typedef uint32_t (*Call4)(void*, void*, void*, void*);

static int cpp(unsigned long code) {
    return code == 0xE06D7363 || code == 0x20474343 ? EXCEPTION_EXECUTE_HANDLER : EXCEPTION_CONTINUE_SEARCH;
}

extern "C" uint32_t larp_guarded_call(Call4 call, void* a, void* b, void* c, void* d, uint32_t error, uint32_t* thrown) {
    __try {
        return call(a, b, c, d);
    } __except (cpp(GetExceptionCode())) {
        *thrown = GetExceptionCode();
        return error;
    }
}

// For the tests: calls that fail as the libraries' do.
extern "C" uint32_t larp_guarded_throws(void* code, void*, void*, void*) {
    if (!code) throw std::bad_alloc();
    RaiseException(*static_cast<uint32_t*>(code), 0, 0, nullptr);
    return 0;
}

extern "C" uint32_t larp_ffx_faults(void*, void*, const void*) {
    static uint32_t* volatile none = nullptr;
    return *none;
}

extern "C" uint32_t larp_ffx_throws(void* context, void*, const void*) {
    if (context) throw *static_cast<uint32_t*>(context);
    throw std::bad_alloc();
}
