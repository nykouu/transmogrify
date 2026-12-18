//! Builds SharpVox, the formant voice in `sharpvox/` (see its
//! README.transmogrify), with its English assets linked in.

use std::path::{Path, PathBuf};

fn main() {
    let root = Path::new("sharpvox");
    println!("cargo:rerun-if-changed=sharpvox");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());

    // The assets are a plain ustar archive, as SharpVox's own pack.py makes.
    let tar_path = out.join("sharpvox_assets.tar");
    {
        let file = std::fs::File::create(&tar_path).unwrap();
        let mut tar = tar::Builder::new(file);
        tar.mode(tar::HeaderMode::Deterministic);
        for name in ["english.dict", "flite.lts"] {
            let path = root.join("data/assets").join(name);
            let mut header = tar::Header::new_ustar();
            header.set_size(std::fs::metadata(&path).unwrap().len());
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_cksum();
            tar.append_data(&mut header, name, std::fs::File::open(&path).unwrap())
                .unwrap();
        }
        tar.finish().unwrap();
    }

    let mut sources: Vec<PathBuf> = std::fs::read_dir(root.join("src"))
        .unwrap()
        .chain(std::fs::read_dir(root.join("platform/lib")).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| matches!(path.extension().and_then(|e| e.to_str()), Some("cpp")))
        .collect();
    sources.push(root.join("shim.cpp"));
    sources.sort();
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .opt_level(2)
        .warnings(false)
        .define("BLD_SHARPVOX", None)
        .include(root)
        .include(root.join("include"))
        .include(root.join("platform/lib"))
        .files(&sources)
        .compile("sharpvox");
    cc::Build::new()
        .opt_level(2)
        .warnings(false)
        .file(root.join("src/AssetArchive.c"))
        .file(root.join("src/IdentityProfiles.c"))
        .file(root.join("data/assets.S"))
        .define(
            "SHARPVOX_ASSETS_PATH",
            Some(format!("\"{}\"", tar_path.display()).as_str()),
        )
        .compile("sharpvox_c");
}
