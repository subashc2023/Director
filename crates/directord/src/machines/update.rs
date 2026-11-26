//! Updating a machine's program: the builds this server offers, how a machine's compares, and
//! the update itself.

use super::*;

use director_machine::update;

/// How long an update waits for its machine: the download (4 minutes at most), the new program's
/// check (10 s), and putting it in place.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(300);

/// How a machine's program compares with the `director-machine` build this server offers for its
/// target (`plans/machine-self-update.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum Program {
    /// It runs that build.
    Same,
    /// It runs another, older or newer: the server's is the one to run.
    Differs,
    /// Its program doesn't say which build it is, so this server can't update it: it couldn't
    /// read its own file (it logs why).
    Unknown,
    /// This server offers no build for it: Linux on ARM, an Intel Mac, a Mac when its release has
    /// no Mac build, or a server without downloads.
    NoBuild,
}

/// A `director-machine` build this server offers: a file in a release's `downloads/` folder,
/// hashed once at startup, since a release's files don't change while it runs.
pub(super) struct Download {
    target: DownloadTarget,
    file: PathBuf,
    /// The file's SHA-256, as a machine's `Build` says its own.
    sha256: String,
}

/// How a machine's program compares with the builds `offered`: `build` is what its hello said,
/// `os` what it reported when it joined.
fn program_of(os: &str, build: Option<&Build>, offered: &[Download]) -> Program {
    let Some(build) = build else {
        // Its architecture is unknown: whether updating it by hand would help goes by its OS.
        return if offered.iter().any(|download| download.target.os() == os) {
            Program::Unknown
        } else {
            Program::NoBuild
        };
    };
    match offered
        .iter()
        .find(|download| download.target.name() == build.target)
    {
        None => Program::NoBuild,
        Some(download) if download.sha256 == build.sha256 => Program::Same,
        Some(_) => Program::Differs,
    }
}

/// A `director-machine` build this server offers (`GET /api/machines/download/{target}`): a file
/// in a release's `downloads/` folder, beside the running `directord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum DownloadTarget {
    /// For x86_64 Linux.
    #[serde(rename = "linux-x86_64")]
    LinuxX86_64,
    /// For x86_64 Windows.
    #[serde(rename = "windows-x86_64")]
    WindowsX86_64,
    /// For macOS on Apple silicon.
    #[serde(rename = "macos-aarch64")]
    MacosAarch64,
}

impl DownloadTarget {
    /// In the order `MachineList::downloads` lists them.
    pub const ALL: [Self; 3] = [Self::LinuxX86_64, Self::WindowsX86_64, Self::MacosAarch64];

    /// Its name, as in its URL and in a machine's `Build::target`.
    fn name(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux-x86_64",
            Self::WindowsX86_64 => "windows-x86_64",
            Self::MacosAarch64 => "macos-aarch64",
        }
    }

    /// The OS it runs on, as a machine reports it when it joins (`std::env::consts::OS`).
    fn os(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux",
            Self::WindowsX86_64 => "windows",
            Self::MacosAarch64 => "macos",
        }
    }

    /// Its file in a release's `downloads/` folder, as `scripts/release-linux.sh` names it.
    pub fn file(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "director-machine-linux-x86_64",
            Self::WindowsX86_64 => "director-machine-windows-x86_64.exe",
            Self::MacosAarch64 => "director-machine-macos-aarch64",
        }
    }

    /// The name it downloads as: the program the join command runs.
    fn saved_as(self) -> &'static str {
        match self {
            Self::LinuxX86_64 | Self::MacosAarch64 => "director-machine",
            Self::WindowsX86_64 => "director-machine.exe",
        }
    }
}

/// `POST /api/machines/:id/update`.
#[derive(Deserialize, TS)]
#[ts(export)]
#[serde(deny_unknown_fields)]
pub struct UpdateProgram {
    /// Even if something is running there, which the update stops.
    pub force: bool,
}

/// `POST /api/machines/:id/update`: replaces the program on one of the caller's machines with
/// this server's build for it, which the machine fetches, checks and restarts on (`Op::Update`).
/// 202 once the new program is in place, the machine then restarting; 409 saying what it would
/// stop, while that runs and `force` isn't given; 400 with why when it runs this build already,
/// doesn't say its build (so can't be updated from here), this server offers no build for it, or it
/// refused (the shell off, a folder only an administrator may write to, a failed download or
/// check); 423 while it's locked; 404 when it isn't theirs; 503 while it's offline or busy; 504
/// when it doesn't answer within 5 minutes, when it may or may not have updated.
pub(super) async fn update_program(
    State(machines): State<Arc<Machines>>,
    Extension(user): Extension<UserId>,
    UrlPath(id): UrlPath<i64>,
    Json(input): Json<UpdateProgram>,
) -> Result<StatusCode, ApiError> {
    let machine = machines.find(user, id).await?.ok_or_else(no_such_machine)?;
    let name = &machine.name;
    if !machines.is_online(id) {
        let offline = unavailable(name, &RelayError::Offline);
        return Err(ApiError::new(StatusCode::SERVICE_UNAVAILABLE, offline));
    }
    let build = machines.relay.build(id);
    let offered = build.as_ref().and_then(|build| {
        machines
            .downloads
            .iter()
            .find(|download| download.target.name() == build.target)
    });
    let program = program_of(&machine.os, build.as_ref(), &machines.downloads);
    let (build, offered) = match (program, &build, offered) {
        (Program::Differs, Some(build), Some(offered)) => (build, offered),
        (Program::Same, ..) => {
            let why = format!("{name} runs this server's build already");
            return Err(ApiError::bad_request(why));
        }
        (Program::Unknown, ..) => {
            let why = format!(
                "{name} didn't say which build it runs, so it can't be updated from here: if \
                 it's an old director-machine, update it by hand once (Add a machine has the \
                 command); otherwise see why its log says it can't read its own file"
            );
            return Err(ApiError::bad_request(why));
        }
        _ => {
            let why = format!("this server offers no build for {name}");
            return Err(ApiError::bad_request(why));
        }
    };
    tracing::info!(
        machine_id = id,
        from = %build.sha256,
        to = %offered.sha256,
        force = input.force,
        "machine updating"
    );
    let op = Op::Update {
        sha256: offered.sha256.clone(),
        force: input.force,
    };
    let answer = machines
        .ask(Some(id), op, UPDATE_TIMEOUT)
        .await
        .map_err(|err| {
            let status = match err {
                RelayError::Offline | RelayError::Busy => StatusCode::SERVICE_UNAVAILABLE,
                RelayError::NoAnswer => StatusCode::GATEWAY_TIMEOUT,
            };
            ApiError::new(status, unavailable(name, &err))
        })?;
    match answer {
        Answer::Updated => {
            tracing::info!(machine_id = id, "machine updated; restarting");
            Ok(StatusCode::ACCEPTED)
        }
        Answer::Busy(running) => Err(ApiError::new(
            StatusCode::CONFLICT,
            format!("{name} would stop {}", would_stop(&running)),
        )),
        Answer::NeedsUnlock => Err(locked(Some(&machine))),
        Answer::Refused(why) => Err(ApiError::bad_request(format!("{name} said: {why}"))),
        _ => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the machine's answer isn't an update's; update director-machine there",
        )),
    }
}

/// What a busy machine's update would stop, for its owner: "1 background job, 2 terminals".
fn would_stop(running: &Running) -> String {
    [
        (running.shells, "shell command"),
        (running.jobs, "background job"),
        (running.harnesses, "harness run"),
        (running.kernels, "Python kernel"),
        (running.terminals, "terminal"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| match count {
        1 => format!("1 {what}"),
        _ => format!("{count} {what}s"),
    })
    .collect::<Vec<_>>()
    .join(", ")
}

/// `GET /api/machines/download/{target}`: a `director-machine` build this server offers, as a
/// file to save. For a login or, with none, a join code that's neither used nor expired
/// (`Authorization: Bearer <code>`), which this doesn't use up: a computer with no browser fetches
/// the program with the code it then joins with. 401 with neither, 404 for a build this server
/// doesn't offer.
pub(super) async fn download(
    State(machines): State<Arc<Machines>>,
    Extension(Caller(caller)): Extension<Caller>,
    target: Result<UrlPath<DownloadTarget>, PathRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    if caller.is_none() && !machines.join_code_is_live(req.headers()).await? {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "sign in first, or send a live join code",
        ));
    }
    serve_download(&machines, target, req).await
}

/// `GET /api/machine/download/{target}`: a `director-machine` build this server offers, for a
/// machine fetching its own update (`Op::Update`) with its token (`Authorization: Bearer
/// <token>`), as its link takes; a login or join code doesn't open it. 401 without the token, 404
/// for a build this server doesn't offer. The public limit doesn't count it: machines behind one
/// router shouldn't share sign-ins' limit, and the token is checked by a SHA-256 alone.
pub(super) async fn machine_download(
    State(machines): State<Arc<Machines>>,
    target: Result<UrlPath<DownloadTarget>, PathRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    let machine = machines.authenticate(req.headers()).await?;
    tracing::info!(machine_id = machine, "machine downloading its update");
    serve_download(&machines, target, req).await
}

/// The build `target` names, as a file to save; 404 for a build this server doesn't offer.
async fn serve_download(
    machines: &Machines,
    target: Result<UrlPath<DownloadTarget>, PathRejection>,
    req: Request,
) -> Result<Response, ApiError> {
    let no_such_download = || ApiError::new(StatusCode::NOT_FOUND, "no such download");
    // A name that isn't a `DownloadTarget` is one more build this server doesn't offer; the
    // target only ever picks a file from `downloads`, so nothing in it reaches a path.
    let UrlPath(target) = target.map_err(|_| no_such_download())?;
    let file = &machines
        .downloads
        .iter()
        .find(|download| download.target == target)
        .ok_or_else(no_such_download)?
        .file;
    let res = ServeFile::new(file).try_call(req).await.map_err(|err| {
        tracing::error!(error = %err, file = %file.display(), "reading a download failed");
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    })?;
    // Its file was there at startup; a release's files don't go while it runs.
    if res.status() == StatusCode::NOT_FOUND {
        return Err(no_such_download());
    }
    let mut res = res.map(Body::new);
    let headers = res.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    let disposition = format!("attachment; filename=\"{}\"", target.saved_as());
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).expect("a file name in plain ASCII"),
    );
    Ok(res)
}

impl Machines {
    /// The same, offering the `director-machine` builds in `dir`, a release's `downloads/`
    /// folder: each `DownloadTarget` whose file is there, hashed here (about 20 ms per build). A
    /// missing folder offers none; a file that can't be read is logged and not offered.
    pub fn with_downloads(self, dir: &Path) -> Self {
        let downloads = DownloadTarget::ALL
            .into_iter()
            .map(|target| (target, dir.join(target.file())))
            .filter(|(_, file)| file.is_file())
            .filter_map(|(target, file)| match update::sha256_of_file(&file) {
                Ok(sha256) => Some(Download {
                    target,
                    file,
                    sha256,
                }),
                Err(err) => {
                    tracing::error!(
                        error = %err,
                        file = %file.display(),
                        "reading a download failed; not offering it"
                    );
                    None
                }
            })
            .collect();
        Self { downloads, ..self }
    }

    /// The builds `with_downloads` found, in `DownloadTarget::ALL`'s order.
    pub fn downloads(&self) -> Vec<DownloadTarget> {
        self.downloads
            .iter()
            .map(|download| download.target)
            .collect()
    }

    /// How the program machine `id` runs, whose OS is `os`, compares with the build this server
    /// offers for it (`program_of`), by its link's hello.
    pub(super) fn program(&self, id: i64, os: &str) -> Program {
        program_of(os, self.relay.build(id).as_ref(), &self.downloads)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::tests::insert_user;

    /// A machine's program, by its hello's build, against the builds offered.
    #[test]
    fn a_program_is_compared_with_the_build_offered_for_its_target() {
        let download = |target, sha256: &str| Download {
            target,
            file: PathBuf::from("unused"),
            sha256: sha256.to_owned(),
        };
        let both = [
            download(DownloadTarget::LinuxX86_64, "aa"),
            download(DownloadTarget::WindowsX86_64, "bb"),
        ];
        let build = |target: &str, sha256: &str| Build {
            target: target.to_owned(),
            sha256: sha256.to_owned(),
        };
        let cases = [
            ("linux", Some(build("linux-x86_64", "aa")), Program::Same),
            (
                "windows",
                Some(build("windows-x86_64", "bb")),
                Program::Same,
            ),
            ("linux", Some(build("linux-x86_64", "bb")), Program::Differs),
            (
                "windows",
                Some(build("windows-x86_64", "aa")),
                Program::Differs,
            ),
            ("linux", None, Program::Unknown),
            ("windows", None, Program::Unknown),
            // Nothing offered for its target, however it reports: this release has no Mac build.
            (
                "macos",
                Some(build("macos-aarch64", "aa")),
                Program::NoBuild,
            ),
            (
                "linux",
                Some(build("linux-aarch64", "aa")),
                Program::NoBuild,
            ),
            ("macos", None, Program::NoBuild),
        ];
        for (os, build, program) in &cases {
            assert_eq!(
                program_of(os, build.as_ref(), &both),
                *program,
                "{os} {build:?}"
            );
        }
        // A server offering only the Linux build, or none.
        let linux = [download(DownloadTarget::LinuxX86_64, "aa")];
        let windows = Some(build("windows-x86_64", "bb"));
        assert_eq!(
            program_of("windows", windows.as_ref(), &linux),
            Program::NoBuild
        );
        assert_eq!(program_of("windows", None, &linux), Program::NoBuild);
        assert_eq!(program_of("linux", None, &[]), Program::NoBuild);
        // A release with a Mac build: a Mac on Apple silicon compares with it, an Intel Mac has
        // none.
        let with_mac = [
            download(DownloadTarget::LinuxX86_64, "aa"),
            download(DownloadTarget::MacosAarch64, "cc"),
        ];
        for (build, program) in [
            (Some(build("macos-aarch64", "cc")), Program::Same),
            (Some(build("macos-aarch64", "aa")), Program::Differs),
            (Some(build("macos-x86_64", "cc")), Program::NoBuild),
            (None, Program::Unknown),
        ] {
            let shown = program_of("macos", build.as_ref(), &with_mac);
            assert_eq!(shown, program, "{build:?}");
        }
        // A target's name is its URL's, and starts with its OS.
        for target in DownloadTarget::ALL {
            assert_eq!(serde_json::to_value(target).unwrap(), target.name());
            assert!(target.name().starts_with(&format!("{}-", target.os())));
        }
    }

    /// On a real socket: what a machine's hello says of its program shows while it's online,
    /// compared with the build this server hashed from its downloads, and nothing once offline.
    #[tokio::test]
    async fn a_linked_machine_shows_whether_it_runs_the_build_offered() {
        use tokio_tungstenite::tungstenite::{self, client::IntoClientRequest};

        let db = Db::open_in_memory().unwrap();
        let token = "ab".repeat(32);
        let token_hash = auth::hash_token(&token);
        let id = db
            .call(move |conn| {
                let user = insert_user(conn, "ann@example.com");
                conn.query_row(
                    "INSERT INTO machines (user_id, name, os, token_hash)
                     VALUES (?1, 'Laptop', 'linux', ?2) RETURNING id",
                    params![user.0, token_hash],
                    |row| row.get::<_, i64>(0),
                )
            })
            .await
            .unwrap();
        let downloads = tempfile::tempdir().unwrap();
        std::fs::write(
            downloads.path().join(DownloadTarget::LinuxX86_64.file()),
            "A",
        )
        .unwrap();
        let machines = Arc::new(Machines::new(db, None).with_downloads(downloads.path()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(
            axum::serve(listener, routes().with_state(Arc::clone(&machines))).into_future(),
        );
        let token = token.as_str();
        let open = |build: Option<Build>| async move {
            let mut request = format!("ws://{addr}/machine/link")
                .into_client_request()
                .unwrap();
            let bearer = format!("Bearer {token}").parse().unwrap();
            request.headers_mut().insert(header::AUTHORIZATION, bearer);
            let mut socket = tokio_tungstenite::connect_async(request).await.unwrap().0;
            let hello = FromMachine::Hello {
                models: None,
                shares: vec![],
                lock: LockState::Off,
                build,
            };
            let hello = tungstenite::Message::text(serde_json::to_string(&hello).unwrap());
            socket.send(hello).await.unwrap();
            socket
        };
        let shown = || {
            machines
                .as_linked(Machine {
                    id,
                    name: "Laptop".to_owned(),
                    os: "linux".to_owned(),
                    online: false,
                    offers_models: false,
                    shares: Vec::new(),
                    lock: LockState::Off,
                    model_teams: Vec::new(),
                    mcp: Vec::new(),
                    harnesses: Vec::new(),
                    program: None,
                    about: String::new(),
                    last_seen_at: String::new(),
                    created_at: String::new(),
                })
                .program
        };
        // Until the hello has been read.
        let until = |program: Option<Program>| async move {
            let waited = tokio::time::timeout(Duration::from_secs(10), async {
                while shown() != program {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            waited
                .await
                .unwrap_or_else(|_| panic!("never shows {program:?}"));
        };
        assert_eq!(shown(), None);
        // SHA-256 of "A", as `update::this_build` would hash a program holding it.
        let a = "559aead08264d5795d3909718cdd05abd49572e84fe55590eef31a88a08fdffd";
        for (build, program) in [
            (Some(("linux-x86_64", a)), Program::Same),
            (
                Some(("linux-x86_64", &"cd".repeat(32)[..])),
                Program::Differs,
            ),
            (None, Program::Unknown),
        ] {
            let build = build.map(|(target, sha256)| Build {
                target: target.to_owned(),
                sha256: sha256.to_owned(),
            });
            let mut socket = open(build).await;
            until(Some(program)).await;
            socket.close(None).await.unwrap();
            until(None).await;
        }
    }
}
