//! The model server a machine offers to its owner's chats (`director-machine models`): Ollama,
//! llama.cpp's server, vLLM, LM Studio or any other OpenAI-compatible server it reaches. A Director
//! server makes two calls through it, `Op::Model`'s: the model list and a chat completion. It
//! never sends a URL or a path, so it reaches no other path of the model server (Ollama's own API
//! can delete and pull models) and no other host.

use std::time::Duration;

use reqwest::{Url, header, redirect};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::protocol::{Answer, FromMachine, ModelCall, Reply, Sent};

/// Most bytes of a response put in one binary message: a model server's own pieces are smaller.
pub const MAX_FRAME_BYTES: usize = 64 << 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A model server's address as `director-machine models` stores it, or why `raw` can't be one:
/// http(s), with a host and nothing after its path, and no user name or password (`status`
/// prints it). The second value warns of plain `http` to another computer.
pub fn check_root(raw: &str) -> Result<(String, Option<String>), String> {
    let url = Url::parse(raw).map_err(|err| format!("{raw} isn't a URL: {err}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{raw} isn't an http(s) URL"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "the address has a user name or password in it, which `director-machine status` \
             would print; give the server's address alone"
                .to_owned(),
        );
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!(
            "{raw} has a query or fragment; give the API's root, such as http://127.0.0.1:11434/v1"
        ));
    }
    let host = url.host_str().ok_or_else(|| format!("{raw} has no host"))?;
    let loopback = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "[::1]";
    let warning = (url.scheme() == "http" && !loopback).then(|| {
        format!(
            "{host} is another computer over plain http: conversations cross the network \
             unencrypted unless the network itself is encrypted (a VPN such as Tailscale)"
        )
    });
    Ok((url.as_str().trim_end_matches('/').to_owned(), warning))
}

/// The model server this machine offers, at the root `check_root` stored.
pub struct ModelServer {
    root: String,
    http: reqwest::Client,
}

impl ModelServer {
    /// Panics if the TLS stack can't initialize, which is a broken installation.
    pub fn new(root: String) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would take the conversation somewhere its owner didn't name.
            .redirect(redirect::Policy::none())
            .build()
            .expect("the HTTP client's TLS stack failed to initialize");
        Self { root, http }
    }

    /// Makes model call `id` and sends its response to `out` as it arrives: `Head`, the body in
    /// pieces of at most `MAX_FRAME_BYTES`, then `End`. A call it won't make (a completion whose
    /// body isn't a JSON object) is answered `Refused` instead; one that fails before any
    /// response gets `End` with the error and no `Head`. It stops as soon as `out` is closed (the
    /// link dropped), and dropping it closes its connection to the model server: the model
    /// server's cue to stop generating. No time limit: the Director server ends the call
    /// (`ToMachine::Abort`) when its own runs out.
    pub async fn forward(&self, id: u64, call: ModelCall, out: &mpsc::Sender<Sent>) {
        let request = match call {
            ModelCall::List => self.http.get(format!("{}/models", self.root)),
            ModelCall::Complete { body } => {
                // The server built it; checking more than its shape would be second-guessing.
                if !serde_json::from_str::<Value>(&body).is_ok_and(|body| body.is_object()) {
                    let refused = Reply {
                        id,
                        answer: Answer::Refused(
                            "a completion's body must be a JSON object".to_owned(),
                        ),
                    };
                    let _ = out.send(Sent::Message(FromMachine::Reply(refused))).await;
                    return;
                }
                self.http
                    .post(format!("{}/chat/completions", self.root))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body)
            }
        };
        let end = |error: Option<String>| Sent::Message(FromMachine::End { id, error });
        let mut response = match request.send().await {
            Ok(response) => response,
            Err(err) => {
                let why = format!("can't reach the model server: {}", err.without_url());
                let _ = out.send(end(Some(why))).await;
                return;
            }
        };
        let headers = response.headers();
        let head = FromMachine::Head {
            id,
            status: response.status().as_u16(),
            event_stream: headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream")),
            retry_after_secs: headers
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse().ok()),
        };
        if out.send(Sent::Message(head)).await.is_err() {
            return;
        }
        loop {
            match response.chunk().await {
                Ok(Some(bytes)) => {
                    for piece in bytes.chunks(MAX_FRAME_BYTES) {
                        let body = Sent::Body {
                            id,
                            bytes: piece.to_vec(),
                        };
                        if out.send(body).await.is_err() {
                            return;
                        }
                    }
                }
                Ok(None) => {
                    let _ = out.send(end(None)).await;
                    return;
                }
                Err(err) => {
                    let why = format!("the model server's reply broke off: {}", err.without_url());
                    let _ = out.send(end(Some(why))).await;
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_is_http_or_https_with_no_credentials_and_warns_of_plain_http_elsewhere() {
        for (raw, root) in [
            ("http://127.0.0.1:11434/v1", "http://127.0.0.1:11434/v1"),
            ("http://localhost:8080/v1/", "http://localhost:8080/v1"),
            ("https://models.example.com", "https://models.example.com"),
        ] {
            assert_eq!(check_root(raw), Ok((root.to_owned(), None)), "{raw}");
        }
        let (root, warning) = check_root("http://gufo.tailnet.ts.net:8000/v1").unwrap();
        assert_eq!(root, "http://gufo.tailnet.ts.net:8000/v1");
        assert!(warning.unwrap().contains("unencrypted"));
        for (raw, says) in [
            (
                "http://me:secret@127.0.0.1:11434/v1",
                "user name or password",
            ),
            ("http://me@127.0.0.1:11434/v1", "user name or password"),
            ("http://127.0.0.1:11434/v1?key=x", "query or fragment"),
            ("ftp://127.0.0.1/v1", "isn't an http(s) URL"),
            ("127.0.0.1:11434", "isn't"),
        ] {
            let err = check_root(raw).unwrap_err();
            assert!(err.contains(says), "{raw}: {err}");
            assert!(!err.contains("secret"), "{err}");
        }
    }
}
