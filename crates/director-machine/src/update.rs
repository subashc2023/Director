//! A machine's own program: which build it is (`this_build`), so its server can tell whether it
//! runs the build the server offers (`plans/machine-self-update.md`).

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::protocol::Build;

/// This program's target as the server names builds: `std::env::consts::OS`-`ARCH`.
pub fn target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// What `director-machine version` prints for `build`: `director-machine <version> <target>
/// <sha256>`.
pub fn version_line(build: &Build) -> String {
    format!(
        "director-machine {} {} {}",
        env!("CARGO_PKG_VERSION"),
        build.target,
        build.sha256
    )
}

/// The build in the file at `exe`: this program's target, and the file's SHA-256. Reads the whole
/// file (about 10 MB for a release).
pub fn this_build(exe: &Path) -> io::Result<Build> {
    Ok(Build {
        target: target(),
        sha256: sha256_of_file(exe)?,
    })
}

/// The SHA-256 of the file at `path`, as 64 lowercase hex digits: a `Build`'s, for a server to
/// hash the builds it offers.
pub fn sha256_of_file(path: &Path) -> io::Result<String> {
    sha256_of(File::open(path)?)
}

/// The SHA-256 of what `reader` holds, as 64 lowercase hex digits.
fn sha256_of(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => hasher.update(&chunk[..read]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_is_the_target_and_the_file_s_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("program");
        // Longer than one read, so the chunks are joined.
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&exe, &bytes).unwrap();
        let build = this_build(&exe).unwrap();
        assert_eq!(build.target, target());
        assert_eq!(build.sha256, hex(&Sha256::digest(&bytes)));
        assert_eq!(build.sha256.len(), 64);
        // A known vector: SHA-256 of nothing.
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(
            this_build(&exe).unwrap().sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(this_build(&dir.path().join("missing")).is_err());
    }
}
