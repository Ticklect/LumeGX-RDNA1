//! Xbox Series shaders to host shaders.
//!
//! An Xbox Series shader is a standard DXBC container ([`dxbc`]). Its `DXIL`
//! part ([`dxil`]) may carry Xbox additions around the LLVM bitcode: an
//! `XDAT` table before it indexing blobs after it, among them `xbop`
//! (compiler options) and the zlib-compressed GFX10 code. The bitcode may use
//! console-only intrinsics, so the GFX10 code is translated in general.

pub mod bvh;
pub mod dxbc;
pub mod dxil;
pub mod emit;
pub mod gfx10;
pub mod io;
pub mod ir;
pub mod native;
pub mod resource;
pub mod spill;
pub mod structure;

pub use dxbc::{Container, FourCC, Part};
pub use dxil::{DxilProgram, ShaderKind, XboxExtras};
pub use native::{
    HwStage, NativeProgram, ResourceType, RootParam, RootType, UsedResource, native_programs,
};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("not a DXBC container")]
    NotDxbc,
    #[error("malformed shader: {0}")]
    Malformed(&'static str),
    #[error("GFX10 code at {offset:#x}: {reason}")]
    Isa { offset: usize, reason: &'static str },
    /// Valid code the translator cannot handle yet: an opcode name or a construct.
    #[error("GFX10 code at {offset:#x}: {what} is not supported")]
    Unsupported { offset: usize, what: &'static str },
}

/// The translator's own sources, by which translations kept on disk tell
/// whether this translator made them (`larp-gpu` `shader_cache`): the
/// BLAKE3 (hex) of every source file of the crate but the data files of
/// the rules by hash (`emit/by_hash/*.rs` and `emit/sites/table.rs`, the
/// tables read by the code of `emit::by_hash` and `emit::sites`: each
/// translation is kept by what of them applies to its program instead,
/// [`emit::rules_for`]), each as its tokens without comments, doc comments
/// and `#[cfg(test)]` items (`build.rs`, `src_hash.rs`). A rebuild that
/// changed no token of the code keeps them (the fork larp-amd, 4436f8f1);
/// a change to comments, documentation or tests alone does too.
pub const SOURCES: &str = env!("LARP_SHADER_SOURCES");

/// How many files [`SOURCES`] is the digest of.
pub const SOURCE_FILES: &str = env!("LARP_SHADER_SOURCE_FILES");

/// The switches the translation of a shader reads (`LARP_...`): part of
/// what a kept translation was made with. A switch read by the translator
/// but missing here is served the translations an earlier run cached with
/// it the other way (`LARP_CASCADE_POINT`, `LARP_RECORDS_CORNER_WEIGHTS`
/// and `LARP_RECORDS_VS_BY_USE` were, until they were added: adding a name
/// changes the host signature, so every kept translation is made once
/// again, and toggling the switch then keys apart). Switches whose
/// resolved value `larp-gpu`'s `shader_cache::host_values` hashes itself
/// (the host-capability and clean-up ones) are not repeated here; the
/// test below holds the two lists against every `LARP_` name in the
/// sources.
pub const SWITCHES: &[&str] = &[
    "LARP_BVH_FENCES",
    "LARP_CASCADE_POINT",
    "LARP_DEFER_DISCARDS",
    "LARP_HEAP_FIRST_LANE",
    "LARP_HEAP_NONUNIFORM",
    "LARP_HOST_WAVE",
    "LARP_LOOP_REPORT",
    "LARP_MESH_COUNTS",
    "LARP_MESH_EDGE_FLAGS",
    "LARP_MESH_RECORDS_INDEXED",
    "LARP_PS_NONUNIFORM_FIRST_LANE",
    "LARP_EMPTY_WALKS",
    "LARP_PS_VIEW_CLAMP",
    "LARP_RECORDS_CORNER_WEIGHTS",
    "LARP_RECORDS_VS_BY_USE",
    "LARP_SHADER_LOOP_LIMIT",
    "LARP_SHADER_OPT",
];

#[cfg(test)]
#[path = "../src_hash.rs"]
mod src_hash;

#[cfg(test)]
mod src_hash_tests {
    use super::src_hash::{canonical, digest};

    /// The files build.rs keys on, in its order: sorted in each folder,
    /// folders where they sort, without the rules' data files.
    fn keyed(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(root.join(dir)).unwrap().map(|e| e.unwrap().path()).collect();
        entries.sort();
        for path in entries {
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            let name = rel.to_string_lossy().replace('\\', "/");
            if path.is_dir() {
                if name != "src/emit/by_hash" {
                    keyed(root, &rel, out);
                }
            } else if name.ends_with(".rs") && name != "src/emit/sites/table.rs" {
                out.push(rel);
            }
        }
    }

    #[test]
    fn the_key_is_the_digest_of_the_sources_as_they_are() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        keyed(root, std::path::Path::new("src"), &mut files);
        assert!(files.iter().any(|f| f.ends_with("emit/lower.rs")));
        assert!(!files.iter().any(|f| f.to_string_lossy().replace('\\', "/").contains("emit/by_hash/")));
        assert_eq!(digest(root, &files).unwrap(), super::SOURCES);
    }

    const CODE: &str = "pub fn f(a: u32) -> u32 {\n    a + 1\n}\n";

    #[test]
    fn comments_doc_comments_and_layout_do_not_count() {
        let commented = "//! The module.\n\n/// Adds one.\npub fn f(a: u32) -> u32 { // here\n    /* the sum */ a\n        + 1\n}\n";
        assert_eq!(canonical(commented).unwrap(), canonical(CODE).unwrap());
    }

    #[test]
    fn test_only_items_do_not_count() {
        let tested = format!(
            "{CODE}#[cfg(test)]\nmod tests {{\n    #[test]\n    fn t() {{ assert_eq!(super::f(1), 2); }}\n}}\n\
             #[cfg(test)]\nconst N: usize = 3;\nstruct S;\nimpl S {{\n    #[cfg(test)]\n    fn only_in_tests() {{}}\n}}\n"
        );
        let plain = format!("{CODE}struct S;\nimpl S {{}}\n");
        assert_eq!(canonical(&tested).unwrap(), canonical(&plain).unwrap());
    }

    #[test]
    fn code_counts() {
        let base = canonical(CODE).unwrap();
        assert_ne!(canonical("pub fn f(a: u32) -> u32 {\n    a + 2\n}\n").unwrap(), base);
        assert_ne!(canonical("pub fn f(a: u32) -> u32 {\n    a - 1\n}\n").unwrap(), base);
        assert_ne!(canonical("pub fn g(a: u32) -> u32 {\n    a + 1\n}\n").unwrap(), base);
        assert_ne!(canonical("fn h(a: &mut u32) { *a += 1; }").unwrap(), canonical("fn h(a: &mut u32) { *a -= 1; }").unwrap());
        // A string's contents count, a doc comment's do not.
        assert_ne!(canonical("const S: &str = \"a\";").unwrap(), canonical("const S: &str = \"b\";").unwrap());
        assert_eq!(canonical("/// a\nconst S: u8 = 1;").unwrap(), canonical("/// b\nconst S: u8 = 1;").unwrap());
    }

    #[test]
    fn other_conditions_than_test_count() {
        let plain = canonical("fn f() {}\n").unwrap();
        assert_ne!(canonical("fn f() {}\n#[cfg(not(test))]\nfn g() {}\n").unwrap(), plain);
        assert_ne!(canonical("fn f() {}\n#[cfg(all(test, windows))]\nfn g() {}\n").unwrap(), plain);
        assert_ne!(canonical("fn f() {}\n#[cfg_attr(test, allow(dead_code))]\nfn g() {}\n").unwrap(), plain);
    }

    /// Every file the key is made of parses (one that did not would go in
    /// as its text, `digest`, and a comment in it would count). The rules'
    /// data files are expressions `include!`d where they are read, not files.
    #[test]
    fn every_keyed_file_parses() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        keyed(root, std::path::Path::new("src"), &mut files);
        for file in &files {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            assert!(canonical(&text).is_ok(), "{} does not parse", file.display());
        }
        assert!(files.len() > 30, "{} files", files.len());
        assert_eq!(super::SOURCES.len(), 64);
        assert_eq!(super::SOURCE_FILES.parse::<usize>().unwrap(), files.len());
    }
}


#[cfg(test)]
mod switches_tests {
    /// Switches `larp-gpu`'s `shader_cache::host_values` hashes by their
    /// resolved value (host capability and switch together), so they need
    /// no entry in [`super::SWITCHES`].
    const RESOLVED_IN_HOST_VALUES: &[&str] = &[
        "LARP_AMD_BRANCHES", "LARP_AMD_NATIVE_FLOAT", "LARP_BARYCENTRICS", "LARP_HALF_CONVERT",
        "LARP_LEGACY_MUL_PLAIN", "LARP_LOAD_X4", "LARP_NATIVE_HALF", "LARP_NO_LIVE_QUADS",
        "LARP_RAW_UNCLAMPED", "LARP_RAY_QUERIES", "LARP_SAME_LOADS", "LARP_SHIFT_SIGN_TEST",
        "LARP_STRUCTURED_EXITS", "LARP_TRIM_GUARDS", "LARP_RDNA1_PACKED_EXPORT",
    ];
    /// Names that do not change a translation's output: test/host
    /// selection and diagnostics, and the build-time source digest.
    const NOT_TRANSLATION_OUTPUT: &[&str] = &[
        "LARP_D3D12_DEBUG", "LARP_DXIL", "LARP_HOST_ADAPTER", "LARP_SHADER_SOURCES",
        "LARP_SHADER_SOURCE_FILES", "LARP_TEST_GBV", "LARP_WARP",
    ];
    fn larp_names(dir: &std::path::Path, out: &mut std::collections::BTreeSet<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                larp_names(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                for (at, _) in text.match_indices("\"LARP_") {
                    let name: String = text[at + 1..]
                        .chars()
                        .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
                        .collect();
                    // Only a whole quoted name: `"LARP_..."` in a comment is not a switch.
                    if name.len() > 5 && text[at + 1 + name.len()..].starts_with('"') {
                        out.insert(name);
                    }
                }
            }
        }
    }
    /// Every `LARP_` switch the translator's sources name is keyed: in
    /// [`super::SWITCHES`], resolved in `host_values`, or not output.
    /// A new switch read by emit and added to none of the three would
    /// serve stale cached translations when toggled.
    #[test]
    fn every_switch_the_translator_reads_is_keyed() {
        let mut names = std::collections::BTreeSet::new();
        larp_names(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut names);
        assert!(names.len() > 20, "{names:?}");
        for name in &names {
            assert!(
                super::SWITCHES.contains(&name.as_str())
                    || RESOLVED_IN_HOST_VALUES.contains(&name.as_str())
                    || NOT_TRANSLATION_OUTPUT.contains(&name.as_str()),
                "{name} is read by the translator but not in the shader-cache key"
            );
        }
        for name in ["LARP_CASCADE_POINT", "LARP_RECORDS_CORNER_WEIGHTS", "LARP_RECORDS_VS_BY_USE"] {
            assert!(super::SWITCHES.contains(&name), "{name}");
        }
        let mut switches: Vec<_> = super::SWITCHES.to_vec();
        switches.sort_unstable();
        switches.dedup();
        assert_eq!(switches.len(), super::SWITCHES.len(), "a switch listed twice");
    }
}
