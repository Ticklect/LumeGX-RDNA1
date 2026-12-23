//! What of `larp.exe` loads before its first line runs.
#![cfg(windows)]

/// A mod's `dxgi.dll` or `d3d12.dll` beside the program must not run before
/// `main` has kept the addresses the game needs below 4 GB.
#[test]
fn no_dll_that_mods_stand_in_for_loads_with_the_program() {
    let bytes = std::fs::read(env!("CARGO_BIN_EXE_larp")).unwrap();
    let image = larp_pe::ImageInfo::parse(&bytes).unwrap();
    let has = |of: &[larp_pe::ImportModule], dll: &str| of.iter().any(|m| m.dll.eq_ignore_ascii_case(dll));
    for dll in ["dxgi.dll", "d3d12.dll", "winmm.dll", "dbghelp.dll"] {
        assert!(!has(&image.imports, dll), "{dll} loads with the program");
    }
    assert!(has(&image.delay_imports, "dxgi.dll"));
}
