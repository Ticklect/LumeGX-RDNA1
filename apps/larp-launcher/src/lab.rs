//! Optional, versioned experiment. Feed text and URLs never select a binary.
use crate::{
    paths::{self, Layer, Root},
    settings::Settings,
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
pub const REV: &str = "2d0f5907cdf52a08c047a23086387227fb162093";
/// Where the pinned Lab package is published: Vista's author, dgm21.
pub const LAB_REPO: &str = "dgm21/LumeGX-Vista";
pub const TAG: &str = "v3.1.0";
pub const ZIP_BYTES: u64 = 21244130;
pub const PACK: &str = "Vista-Lab-SonicRaT-2d0f590.zip";
pub const HASH: &str = "84211D7BAA98461C78828CBCB1E36874D5FDCE5AEFE2C5C8B69F463216F54345";
const FILES: &str = include_str!("sonic.sha256");
pub(crate) const RUNTIME: &[&str] = &[
    "D3D12/D3D12Core.dll",
    "D3D12/d3d12SDKLayers.dll",
    "msvcp140.dll",
    "vcruntime140.dll",
    "vcruntime140_1.dll",
    "fsr/amd_fidelityfx_loader_dx12.dll",
    "fsr/amd_fidelityfx_upscaler_dx12.dll",
    "fsr/amd_fidelityfx_framegeneration_dx12.dll",
];
pub fn home(root: &Root) -> PathBuf {
    root.dir.join("Vista-Lab").join("SonicRaT-2d0f590")
}
pub fn compatible(root: &Root) -> bool {
    root.packaged
        && matches!(
            root.version.as_str(),
            "1.0.7" | "1.0.8-beta.1" | "1.0.8-beta.2" | "1.0.8-beta.3"
        )
        && RUNTIME
            .iter()
            .all(|f| root.dir.join("bin").join(f).is_file())
}
fn plain(p: &Path) -> Result<fs::Metadata> {
    let m = fs::symlink_metadata(p)?;
    ensure!(m.file_attributes() & 0x400 == 0, "Link: {}", p.display());
    Ok(m)
}
fn copy_file(from: &Path, to: &Path) -> Result<()> {
    ensure!(plain(from)?.is_file(), "Not a file");
    fs::create_dir_all(to.parent().context("Path")?)?;
    let mut dst = fs::File::create_new(to)?;
    std::io::copy(&mut fs::File::open(from)?, &mut dst)?;
    Ok(())
}
fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    ensure!(plain(from)?.is_dir(), "Directory");
    fs::create_dir(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let dst = to.join(item.file_name());
        if plain(&item.path())?.is_dir() {
            copy_tree(&item.path(), &dst)?
        } else {
            copy_file(&item.path(), &dst)?
        }
    }
    Ok(())
}
fn verify_engine(dir: &Path) -> Result<()> {
    let bin = dir.join("bin");
    for folder in [&bin, &bin.join("shader-replace")] {
        plain(folder)?;
    }
    ensure!(
        fs::read_dir(bin.join("shader-replace"))?.count() + 1 == FILES.lines().count(),
        "Unexpected shaders"
    );
    for row in FILES.lines() {
        let (hash, file) = row.split_once("  ").context("SHA-256")?;
        let path = dir.join(file);
        ensure!(
            plain(&path)?.is_file() && larp_net::sha256_file(&path)?.eq_ignore_ascii_case(hash),
            "SHA-256 · {file}"
        );
    }
    Ok(())
}
pub fn install(root: &Root, archive: Option<&Path>, mods: bool) -> Result<()> {
    ensure!(compatible(root) && !paths::game_running(), "LumeGX");
    let dest = home(root);
    let base = dest.parent().context("Vista-Lab")?;
    if !base.try_exists()? {
        fs::create_dir(base)?;
    }
    plain(base)?;
    ensure!(!dest.try_exists()?, "{}", dest.display());
    let tmp = base.join(format!(
        ".staging-{}-{}",
        std::process::id(),
        paths::stamp_now()
    ));
    fs::create_dir(&tmp)?;
    let result = (|| -> Result<()> {
        let package = tmp.join("pack.zip");
        if let Some(archive) = archive {
            ensure!(plain(archive)?.len() == ZIP_BYTES, "SHA-256 · {PACK}");
            copy_file(archive, &package)?;
        } else {
            // dgm21's release hosts the pinned package (checked by its SHA-256 below).
            let url = format!("https://github.com/{LAB_REPO}/releases/download/{TAG}/{PACK}");
            larp_net::download(&url, &package, |_, _| {})?;
        }
        ensure!(
            larp_net::sha256_file(&package)?.eq_ignore_ascii_case(HASH),
            "SHA-256 · {PACK}"
        );
        let ready = tmp.join("profile");
        larp_net::unzip(&package, &ready, &["bin".to_string()])?;
        verify_engine(&ready)?;
        for f in RUNTIME {
            copy_file(&root.dir.join("bin").join(f), &ready.join("bin").join(f))?;
        }
        for f in ["data", "mods", "controls.ini"] {
            let from = root.dir.join(f);
            if (f == "mods" && !mods) || !from.try_exists()? {
                continue;
            }
            let dst = ready.join(f);
            if f == "controls.ini" {
                copy_file(&from, &dst)?
            } else {
                copy_tree(&from, &dst)?
            }
        }
        fs::write(ready.join("VERSION"), "1.0.7")?;
        fs::write(ready.join("revision"), REV)?;
        ensure!(!paths::game_running() && !dest.try_exists()?, "LumeGX");
        fs::rename(&ready, &dest)?;
        Ok(())
    })();
    // Only the private staging directory created above is disposable.
    let _ = fs::remove_dir_all(&tmp);
    result
}
pub fn trial(root: &Root, s: &Settings) -> Result<(Layer, Settings)> {
    ensure!(compatible(root), "LumeGX");
    let dir = home(root);
    plain(&root.dir.join("Vista-Lab"))?;
    plain(&dir)?;
    ensure!(fs::read_to_string(dir.join("revision"))? == REV, "SonicRaT");
    verify_engine(&dir)?;
    let bin = dir.join("bin");
    for f in RUNTIME {
        let local = bin.join(f);
        plain(local.parent().context("DLL")?)?;
        plain(&local)?;
        ensure!(
            larp_net::sha256_file(&local)? == larp_net::sha256_file(&root.dir.join("bin").join(f))?,
            "DLL · {f}"
        );
    }
    for f in ["data", "cache", "logs", "mods", "controls.ini"] {
        let path = dir.join(f);
        if path.try_exists()? {
            plain(&path)?;
        }
    }
    for folder in [&bin, &bin.join("D3D12"), &bin.join("fsr")] {
        for entry in fs::read_dir(folder)? {
            let path = entry?.path();
            let relative = path
                .strip_prefix(&bin)?
                .to_string_lossy()
                .replace('\\', "/");
            ensure!(
                relative == "larp.exe"
                    || matches!(relative.as_str(), "shader-replace" | "D3D12" | "fsr")
                    || RUNTIME.contains(&relative.as_str()),
                "Unexpected file · {relative}"
            );
        }
    }
    let layer = Layer {
        home: dir,
        exe: bin.join("larp.exe"),
        replace: Some(bin.join("shader-replace")),
        bin,
    };
    let mut opts = s.clone();
    // Never inherit manual path overrides that could point back at the official saves.
    opts.set("extra", "LARP_RECORDS_CORNER_WEIGHTS=1");
    // Off sends `LARP_MESH_SKIP_BINDS=0` and `LARP_MESH_DEFER_PIPELINE=0`: the plain mesh path.
    for key in ["cpu_reuse", "mesh_defer"] {
        opts.set(key, "off");
    }
    opts.set("cpu_workers", "5");
    opts.set("world_lod", "keep");
    if opts.get("frame_generation").starts_with("xess") {
        opts.set("frame_generation", "off");
    }
    Ok((layer, opts))
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Example(PathBuf);
    impl Drop for Example {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn fixture() -> Result<Example> {
        let dir = std::env::temp_dir().join(format!(
            "vista-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&dir)?;
        let tmp = Example(dir.clone());
        for file in RUNTIME.iter().copied().chain(["larp.exe"]) {
            let path = dir.join("bin").join(file);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, "fixture")?;
        }
        fs::write(dir.join("VERSION"), "1.0.8-beta.2")?;
        fs::create_dir(dir.join("data"))?;
        fs::create_dir(dir.join("mods"))?;
        fs::write(dir.join("data/save"), "original")?;
        fs::write(dir.join("mods/test"), "mod")?;
        fs::write(dir.join("controls.ini"), "gamepad")?;
        Ok(tmp)
    }
    #[test]
    fn refuses_unknown_hosts_and_missing_dependencies() -> Result<()> {
        let ex = fixture()?;
        let mut r = Root::at(&ex.0);
        assert!(compatible(&r));
        r.version = "2.0.0".into();
        assert!(!compatible(&r));
        fs::remove_file(ex.0.join("bin").join(RUNTIME[0]))?;
        assert!(!compatible(&Root::at(&ex.0)));
        Ok(())
    }
    #[test]
    fn refuses_untrusted_input_without_changing_original() -> Result<()> {
        let ex = fixture()?;
        let r = Root::at(&ex.0);
        let fake = ex.0.join(PACK);
        fs::File::create(&fake)?.set_len(ZIP_BYTES)?;
        if !paths::game_running() {
            let err = install(&r, Some(&fake), false).unwrap_err();
            assert!(err.to_string().contains("SHA-256"));
        }
        assert!(!home(&r).exists());
        assert_eq!(fs::read_to_string(ex.0.join("data/save"))?, "original");
        Ok(())
    }
    #[test]
    #[ignore = "requires the separate pinned pack via VISTA_LAB_PACK"]
    fn isolated_install_and_dry_run() -> Result<()> {
        let archive = PathBuf::from(std::env::var("VISTA_LAB_PACK")?);
        for mods in [false, true] {
            let ex = fixture()?;
            let r = Root::at(&ex.0);
            install(&r, Some(&archive), mods)?;
            let dir = home(&r);
            assert_eq!(dir.join("mods/test").exists(), mods);
            assert_eq!(fs::read_to_string(dir.join("data/save"))?, "original");
            assert_eq!(fs::read_to_string(dir.join("controls.ini"))?, "gamepad");
            fs::write(dir.join("data/save"), "trial")?;
            assert!(install(&r, Some(&archive), mods).is_err());
            assert_eq!(fs::read_to_string(dir.join("data/save"))?, "trial");
            assert_eq!(fs::read_to_string(ex.0.join("data/save"))?, "original");
            let mut initial = Settings::default();
            initial.set("extra", "LARP_DATA_DIR=wrong;LARP_CACHE_DIR=wrong");
            let (layer, s) = trial(&r, &initial)?;
            let env = crate::play::environment(&s, &layer, true, "dry");
            for (key, relative) in [
                ("LARP_DATA_DIR", "data"),
                ("LARP_CACHE_DIR", "cache"),
                ("LARP_SHADER_REPLACE", "bin/shader-replace"),
                ("LARP_CONTROLS_INI", "controls.ini"),
            ] {
                assert!(
                    env.iter()
                        .any(|(k, v)| k == key && Path::new(v) == dir.join(relative)),
                    "{key}"
                );
            }
            assert!(env.contains(&("LARP_RECORDS_CORNER_WEIGHTS".into(), "1".into())));
            assert_eq!(fs::read_to_string(ex.0.join("bin/larp.exe"))?, "fixture");
            assert_eq!(
                initial.get("extra"),
                "LARP_DATA_DIR=wrong;LARP_CACHE_DIR=wrong"
            );
            let extra = layer.bin.join("test.dll");
            fs::write(&extra, "unexpected")?;
            assert!(trial(&r, &initial).is_err());
            fs::remove_file(extra)?;
            fs::write(&layer.exe, "tamper")?;
            assert!(trial(&r, &initial).is_err());
        }
        Ok(())
    }
}

#[path = "progress.rs"]
pub mod progress;
