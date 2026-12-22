//! With the `sdk` feature: compiles the shim against Sony's SDK and puts the
//! SDK's libraries next to the program in the target directory.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CRSDK_DIR");
    #[cfg(feature = "sdk")]
    sdk::build();
}

#[cfg(feature = "sdk")]
mod sdk {
    use std::path::{Path, PathBuf};

    pub fn build() {
        let root = std::env::var_os("CRSDK_DIR").map(PathBuf::from).expect(
            "set CRSDK_DIR to the unpacked Camera Remote SDK (the folder with \
             app/CRSDK and external/crsdk), or build without `--features sdk`",
        );
        let headers = root.join("app").join("CRSDK");
        let libraries = root.join("external").join("crsdk");
        assert!(
            headers.join("CameraRemote_SDK.h").is_file() && libraries.join("Cr_Core.lib").is_file(),
            "CRSDK_DIR ({}) has no app/CRSDK/CameraRemote_SDK.h or no external/crsdk/Cr_Core.lib",
            root.display()
        );

        println!("cargo:rerun-if-changed=shim/shim.cpp");
        cc::Build::new()
            .cpp(true)
            .std("c++17")
            .file("shim/shim.cpp")
            .include(&headers)
            .define("UNICODE", None)
            .define("_UNICODE", None)
            .flag("/utf-8")
            .flag("/EHsc")
            .warnings(false)
            .compile("onyxcast_crsdk_shim");

        println!("cargo:rustc-link-search=native={}", libraries.display());
        println!("cargo:rustc-link-lib=dylib=Cr_Core");
        // Loaded on first use: without the DLL the program still starts and
        // can say so, instead of Windows showing an error window.
        println!("cargo:rustc-link-lib=dylib=delayimp");
        println!("cargo:rustc-link-arg=/DELAYLOAD:Cr_Core.dll");

        // OUT_DIR is somewhere in <target>/<profile>/build, and the program
        // goes to <target>/<profile>.
        let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        let mut parents = out.ancestors();
        parents.find(|p| p.file_name().is_some_and(|n| n == "build"));
        let beside = parents.next().expect("the target directory");
        copy(&libraries, beside);
    }

    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            if path.is_dir() {
                copy(&path, &target);
            } else if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("dll"))
            {
                std::fs::copy(&path, &target)
                    .unwrap_or_else(|e| panic!("copying {}: {e}", path.display()));
            }
        }
    }
}
