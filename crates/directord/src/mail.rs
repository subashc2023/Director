//! Mail (`plans/sign-in-anywhere.md`, piece 5): sign-in approvals and security notices, sent
//! through any SMTP service (Postmark, Resend, SES, Fastmail, Gmail) named by
//! `DIRECTOR_SMTP_URL` (`smtps://user:password@host:465`, or `smtp://…:587`, which upgrades to
//! TLS), from `DIRECTOR_MAIL_FROM` (`Director <director@example.com>`). Only on a server with a
//! public URL, which its links need. Without them, nothing is sent and the web app offers no
//! email. `directord mail-test <address>` checks the settings.
//!
//! TLS is rustls with aws-lc-rs and the OS trust store, as for the providers' HTTPS. The URL holds
//! the service's password: no error or log line repeats it.

use std::time::Duration;

use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

/// How long sending one message may take, connecting included.
const SEND_WITHIN: Duration = Duration::from_secs(10);

/// Where mail goes out, and from whom. A clone sends through the same service.
#[derive(Clone)]
pub struct Mailer {
    transport: Transport,
    from: Mailbox,
    /// The server's public URL, which links start with: `https://director.example.com`.
    base: String,
}

#[derive(Clone)]
enum Transport {
    Smtp(AsyncSmtpTransport<Tokio1Executor>),
    /// Keeps what it's given, for tests.
    #[cfg(test)]
    Stub(lettre::transport::stub::AsyncStubTransport),
}

impl Mailer {
    /// From `DIRECTOR_SMTP_URL` and `DIRECTOR_MAIL_FROM`, for a server at `public_origin`. `None`
    /// when `DIRECTOR_SMTP_URL` is unset or empty; an error when it or `DIRECTOR_MAIL_FROM` is
    /// malformed or missing, or the server has no public URL.
    pub fn from_env(public_origin: Option<&str>) -> Result<Option<Self>, String> {
        let url = std::env::var("DIRECTOR_SMTP_URL").unwrap_or_default();
        if url.is_empty() {
            return Ok(None);
        }
        let from = std::env::var("DIRECTOR_MAIL_FROM")
            .map_err(|_| "DIRECTOR_MAIL_FROM: set it with DIRECTOR_SMTP_URL".to_owned())?;
        let base = public_origin.ok_or_else(|| {
            "DIRECTOR_SMTP_URL needs DIRECTOR_PUBLIC_URL: its emails link to the server".to_owned()
        })?;
        Self::new(&url, &from, base).map(Some)
    }

    /// Sends through the SMTP service `url`, as `from`, with links to `base`.
    pub fn new(url: &str, from: &str, base: &str) -> Result<Self, String> {
        let from = parse_from(from)?;
        // The URL holds the password: its error says only what was wrong with its shape.
        let builder = AsyncSmtpTransport::<Tokio1Executor>::from_url(url).map_err(|_| {
            "DIRECTOR_SMTP_URL isn't an smtps:// or smtp:// URL with a host".to_owned()
        })?;
        let mut builder = builder.timeout(Some(SEND_WITHIN));
        // Say who's sending by the server's own name, not this computer's.
        if let Some(domain) = domain_of(base) {
            builder = builder.hello_name(ClientId::Domain(domain));
        }
        Ok(Self {
            transport: Transport::Smtp(builder.build()),
            from,
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// A mailer that keeps what it sends, and the transport to read it from.
    #[cfg(test)]
    pub fn stub(base: &str) -> (Self, lettre::transport::stub::AsyncStubTransport) {
        let stub = lettre::transport::stub::AsyncStubTransport::new_ok();
        let mailer = Self {
            transport: Transport::Stub(stub.clone()),
            from: parse_from("Director <director@example.com>").unwrap(),
            base: base.to_owned(),
        };
        (mailer, stub)
    }

    /// The server's address with `path`: a link for a message.
    pub fn link(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Sends `body`, plain text, to `to` under `subject`, within 10 seconds. The error is for the
    /// log and the user: it never holds the service's password.
    pub async fn send(&self, to: &str, subject: &str, body: String) -> Result<(), String> {
        let to: Mailbox = to
            .parse()
            .map_err(|_| format!("{to} isn't an email address"))?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body)
            .map_err(|err| format!("the message didn't build: {err}"))?;
        let sent = match &self.transport {
            Transport::Smtp(smtp) => tokio::time::timeout(SEND_WITHIN, smtp.send(message))
                .await
                .map_err(|_| "the mail service took over 10 seconds".to_owned())?
                .map(|_| ())
                .map_err(|err| smtp_error(&err)),
            #[cfg(test)]
            Transport::Stub(stub) => stub
                .send(message)
                .await
                .map_err(|err| format!("the stub refused it: {err}")),
        };
        if let Err(err) = &sent {
            tracing::warn!(error = %err, "an email wasn't sent");
        }
        sent
    }
}

/// `DIRECTOR_MAIL_FROM`, as a mailbox: `Director <director@example.com>`, or the address alone.
fn parse_from(raw: &str) -> Result<Mailbox, String> {
    raw.trim()
        .parse()
        .map_err(|_| format!("DIRECTOR_MAIL_FROM: {raw} isn't an email address"))
}

/// The host of `base`, an https origin.
fn domain_of(base: &str) -> Option<String> {
    let host = base.split_once("://")?.1.split(['/', ':']).next()?;
    (!host.is_empty()).then(|| host.to_owned())
}

/// What an SMTP failure says, without the URL: whether the service refused or couldn't be
/// reached, and its own words when it answered.
fn smtp_error(err: &lettre::transport::smtp::Error) -> String {
    if err.is_permanent() || err.is_transient() {
        format!("the mail service refused it: {err}")
    } else {
        "the mail service couldn't be reached, or its TLS didn't verify".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_are_an_smtp_url_and_a_from_address() {
        let base = "https://director.example.com";
        for url in [
            "smtps://apikey:secret@smtp.example.com:465",
            "smtp://apikey:secret@smtp.example.com:587?tls=required",
        ] {
            assert!(
                Mailer::new(url, "Director <d@example.com>", base).is_ok(),
                "{url}"
            );
        }
        let err = Mailer::new("https://user:hunter2@example.com", "d@example.com", base)
            .err()
            .unwrap();
        assert!(!err.contains("hunter2"), "{err}");
        assert!(Mailer::new("smtps://smtp.example.com", "not an address", base).is_err());
        assert_eq!(domain_of(base).as_deref(), Some("director.example.com"));
        assert_eq!(
            domain_of("https://example.com:8443/x").as_deref(),
            Some("example.com")
        );
    }

    #[tokio::test]
    async fn a_message_goes_to_its_address_as_plain_text() {
        let (mailer, stub) = Mailer::stub("https://director.example.com");
        assert_eq!(
            mailer.link("/approve#t"),
            "https://director.example.com/approve#t"
        );
        mailer
            .send(
                "ann@example.com",
                "Sign in to Director?",
                "Hello".to_owned(),
            )
            .await
            .unwrap();
        let sent = stub.messages().await;
        assert_eq!(sent.len(), 1);
        let (envelope, raw) = &sent[0];
        assert_eq!(envelope.to()[0].to_string(), "ann@example.com");
        assert!(raw.contains("Subject: Sign in to Director?"), "{raw}");
        assert!(raw.contains("Content-Type: text/plain"), "{raw}");
        assert!(mailer.send("nobody", "x", String::new()).await.is_err());
    }
}
