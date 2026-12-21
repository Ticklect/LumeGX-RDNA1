// Runs a call into the host driver's shader compiler so that a fault in it comes back to the
// caller instead of ending the process. C, as __try cannot share a function with C++ unwinding.
#include <stdint.h>
#include <windows.h>

struct larp_fault {
    uint32_t code;
    uint32_t pad;
    uint64_t at;
};

static int take(const EXCEPTION_POINTERS* e, struct larp_fault* fault) {
    const EXCEPTION_RECORD* r = e->ExceptionRecord;
    switch (r->ExceptionCode) {
        case EXCEPTION_ACCESS_VIOLATION:
        case EXCEPTION_ILLEGAL_INSTRUCTION:
        case EXCEPTION_INT_DIVIDE_BY_ZERO:
            fault->code = r->ExceptionCode;
            fault->at = (uint64_t)(uintptr_t)r->ExceptionAddress;
            return EXCEPTION_EXECUTE_HANDLER;
        default:
            return EXCEPTION_CONTINUE_SEARCH;
    }
}

// 1 if call(context) returned, 0 if it faulted (then *fault says how).
int larp_guarded(void (*call)(void*), void* context, struct larp_fault* fault) {
    __try {
        call(context);
        return 1;
    } __except (take(GetExceptionInformation(), fault)) {
        return 0;
    }
}
