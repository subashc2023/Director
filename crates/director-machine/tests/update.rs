//! `update::install` on the real program: build B is this build with 16 bytes appended, so it
//! still runs but its SHA-256 differs, served by a stand-in for the server's download route.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use director_machine::protocol::Build;
use director_machine::update;

/// This build of the program.
const PROGRAM: &str = env!("CARGO_BIN_EXE_director-machine");

/// Answers every request with `status` and `body`, and keeps each request's head.
fn serve(status: &'static str, body: Vec<u8>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/api/machine/download/x",
        listener.local_addr().unwrap()
    );
    let heads = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&heads);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            kept.lock().unwrap().push(head);
            let answer = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(answer.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (url, heads)
}

/// The build `bytes` would be.
fn build_of(bytes: &[u8]) -> Build {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hashed");
    std::fs::write(&file, bytes).unwrap();
    Build {
        target: update::target(),
        sha256: update::sha256_of_file(&file).unwrap(),
    }
}

/// This build with `tag` appended 16 times: still a program that runs, with its own SHA-256.
fn variant(tag: u8) -> Vec<u8> {
    let mut bytes = std::fs::read(PROGRAM).unwrap();
    bytes.extend([tag; 16]);
    bytes
}

fn beside(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// What `<exe> version` prints.
fn version(exe: &Path) -> String {
    let output = std::process::Command::new(exe)
        .arg("version")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

async fn install(
    status: &'static str,
    served: Vec<u8>,
    exe: &Path,
    want: &Build,
) -> Result<(), String> {
    let (url, heads) = serve(status, served);
    let download = reqwest::Client::new().get(url).bearer_auth("the-token");
    let installed = update::install(download, exe, want, || None).await;
    // The machine's token goes with the download.
    let heads = heads.lock().unwrap();
    assert!(
        heads.iter().all(|head| head
            .to_ascii_lowercase()
            .contains("authorization: bearer the-token")),
        "{heads:?}"
    );
    installed
}

/// A machine locked while the build downloads keeps its program: the lock is asked again
/// right before the swap.
#[tokio::test]
async fn an_update_finished_on_a_locked_machine_is_not_put_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir
        .path()
        .join(format!("director-machine{}", std::env::consts::EXE_SUFFIX));
    let a = std::fs::read(PROGRAM).unwrap();
    std::fs::write(&exe, &a).unwrap();
    let b = variant(1);
    let (url, _) = serve("200 OK", b.clone());
    let download = reqwest::Client::new().get(url).bearer_auth("the-token");
    let why = update::install(download, &exe, &build_of(&b), || {
        Some("the machine was locked".to_owned())
    })
    .await
    .unwrap_err();
    assert!(why.contains("locked"), "{why}");
    assert_eq!(std::fs::read(&exe).unwrap(), a);
    assert!(!beside(&exe, ".new").exists());
    assert!(!beside(&exe, ".old").exists());
}

#[tokio::test]
async fn an_update_replaces_the_program_only_with_a_build_that_checks_out() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir
        .path()
        .join(format!("director-machine{}", std::env::consts::EXE_SUFFIX));
    let a = std::fs::read(PROGRAM).unwrap();
    std::fs::write(&exe, &a).unwrap();
    let (old, new) = (beside(&exe, ".old"), beside(&exe, ".new"));

    // B goes in, A is kept beside it, and B runs and says it is B.
    let (b, c) = (variant(1), variant(2));
    let want_b = build_of(&b);
    install("200 OK", b.clone(), &exe, &want_b).await.unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), b);
    assert_eq!(std::fs::read(&old).unwrap(), a);
    assert!(!new.exists());
    assert_eq!(version(&exe), update::version_line(&want_b));

    // A second update keeps the program it replaces, B, as the one to go back to.
    install("200 OK", c.clone(), &exe, &build_of(&c))
        .await
        .unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), c);
    assert_eq!(std::fs::read(&old).unwrap(), b);

    // Each of these leaves C running, B kept, and no `.new` behind.
    let unchanged = || {
        assert_eq!(std::fs::read(&exe).unwrap(), c);
        assert_eq!(std::fs::read(&old).unwrap(), b);
        assert!(!new.exists());
    };
    // A download that isn't the build the server named.
    let why = install("200 OK", variant(3), &exe, &want_b)
        .await
        .unwrap_err();
    assert!(why.contains("SHA-256"), "{why}");
    unchanged();
    // A file with the named hash that isn't a program that runs here.
    let junk = b"not a program".to_vec();
    let why = install("200 OK", junk.clone(), &exe, &build_of(&junk))
        .await
        .unwrap_err();
    assert!(
        why.contains("won't run") || why.contains("`version` failed"),
        "{why}"
    );
    unchanged();
    // A program that runs and has the named hash, but is for another target than the one named.
    let other_target = Build {
        target: "plan9-mips".to_owned(),
        ..want_b.clone()
    };
    let why = install("200 OK", b.clone(), &exe, &other_target)
        .await
        .unwrap_err();
    assert!(why.contains("not the build the server named"), "{why}");
    unchanged();
    // The server refusing it.
    let why = install("404 Not Found", Vec::new(), &exe, &want_b)
        .await
        .unwrap_err();
    assert!(why.contains("404"), "{why}");
    unchanged();
}

/// A folder the program's user can't write to (an isolated install) is refused before any
/// download, naming the folder.
#[cfg(unix)]
#[tokio::test]
async fn an_update_is_refused_where_only_an_administrator_can_replace_the_program() {
    use std::os::unix::fs::PermissionsExt;

    // Root writes anywhere: there's nothing to refuse.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: running as root");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("director-machine");
    std::fs::write(&exe, std::fs::read(PROGRAM).unwrap()).unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
    let b = variant(1);
    let (url, heads) = serve("200 OK", b.clone());
    let download = reqwest::Client::new().get(url).bearer_auth("the-token");
    let why = update::install(download, &exe, &build_of(&b), || None)
        .await
        .unwrap_err();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(why.contains("only an administrator"), "{why}");
    assert!(why.contains(&dir.path().display().to_string()), "{why}");
    assert!(heads.lock().unwrap().is_empty(), "nothing downloaded");
}
