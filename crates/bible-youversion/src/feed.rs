//! Where verse art, videos and the Verse of the Day calendar come from.
//!
//! Anyone with a YouVersion app key can fetch them from YouVersion directly. A
//! person who runs their own bible-api server can point the app at it instead:
//! the server takes the same `X-YVP-App-Key` header, and when the key is its
//! own it answers from cached copies. Returns raw JSON; parsing is the
//! caller's job. Blocking.

use url::{Host, Url};

use crate::client::{Client, Error};

/// 99 per page, so far more than any chapter or the whole video catalog needs.
const MAX_PAGES: usize = 8;

#[derive(Clone)]
pub enum Feed {
    /// A bible-api server, given the person's YouVersion key.
    Server(Client),
    /// The YouVersion Platform API.
    YouVersion(Client),
}

/// `url` as a request base, if it is safe to send a key to: HTTPS, or plain
/// HTTP on this machine.
pub fn server_base(url: &str) -> Option<String> {
    let parsed = Url::parse(url.trim()).ok()?;
    let local = match parsed.host()? {
        Host::Domain(name) => name == "localhost",
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };
    let safe = parsed.scheme() == "https" || (parsed.scheme() == "http" && local);
    let plain = parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none();
    (safe && plain).then(|| parsed.as_str().trim_end_matches('/').to_string())
}

impl Feed {
    pub fn youversion(app_key: impl Into<String>) -> Self {
        Feed::YouVersion(Client::new(app_key))
    }

    /// `None` if `url` isn't one the key may be sent to.
    pub fn server(app_key: impl Into<String>, url: &str) -> Option<Self> {
        Some(Feed::Server(Client::without_redirects(
            app_key,
            server_base(url)?,
        )))
    }

    pub fn is_server(&self) -> bool {
        matches!(self, Feed::Server(_))
    }

    /// The year's Verse of the Day calendar.
    pub fn calendar(&self) -> Result<String, Error> {
        match self {
            Feed::Server(client) => client.get("/api/v1/chapter-guide", &[]),
            Feed::YouVersion(client) => client.get("/v1/verse-of-the-days", &[english()]),
        }
    }

    /// Everything a server knows about one chapter (`JHN.1`).
    pub fn server_chapter(&self, chapter: &str) -> Result<String, Error> {
        let Feed::Server(client) = self else {
            return Err(Error::NotFound);
        };
        client.get(
            &format!("/api/v1/chapter-guide/{chapter}"),
            &[("translation", "bsb".into())],
        )
    }

    /// YouVersion art for a verse range (`JHN.1.1-51`), one body per page.
    pub fn images(&self, passage: &str) -> Result<Vec<String>, Error> {
        self.pages("/v1/images", &[("passage_id", passage.into()), english()])
    }

    /// YouVersion's English video catalog, one body per page.
    pub fn videos(&self) -> Result<Vec<String>, Error> {
        self.pages("/v1/videos", &[english()])
    }

    fn pages(&self, path: &str, query: &[(&str, String)]) -> Result<Vec<String>, Error> {
        let Feed::YouVersion(client) = self else {
            return Err(Error::NotFound);
        };
        let mut query = query.to_vec();
        query.push(("page_size", "99".into()));
        let mut bodies = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut page = query.clone();
            if let Some(token) = &token {
                page.push(("page_token", token.clone()));
            }
            let body = client.get(path, &page)?;
            let next = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("next_page_token")?.as_str().map(str::to_string))
                .filter(|next| !next.is_empty() && token.as_ref() != Some(next));
            bodies.push(body);
            match next {
                Some(next) => token = Some(next),
                None => break,
            }
        }
        Ok(bodies)
    }
}

fn english() -> (&'static str, String) {
    ("language_ranges[]", "en".into())
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Serves `bodies` in order and records each request's head.
    fn serve(bodies: Vec<&'static str>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for (stream, body) in listener.incoming().flatten().zip(bodies) {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                    head.push_str(&line);
                    line.clear();
                }
                log.lock().unwrap().push(head);
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, seen)
    }

    #[test]
    fn only_https_or_this_machine_gets_a_key() {
        assert_eq!(
            server_base(" https://api.example.test/ ").as_deref(),
            Some("https://api.example.test")
        );
        assert!(server_base("http://localhost:3000").is_some());
        assert!(server_base("http://127.0.0.1:3000").is_some());
        for bad in [
            "",
            "api.example.test",
            "http://api.example.test",
            "https://user:pass@api.example.test",
            "https://api.example.test/?a=b",
            "ftp://api.example.test",
        ] {
            assert!(server_base(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn server_requests_carry_the_youversion_key() {
        let (url, seen) = serve(vec!["{}", "{}"]);
        let feed = Feed::server("test-key", &url).unwrap();
        feed.calendar().unwrap();
        feed.server_chapter("JHN.1").unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen[0].starts_with("GET /api/v1/chapter-guide HTTP"));
        assert!(seen[1].starts_with("GET /api/v1/chapter-guide/JHN.1?translation=bsb"));
        assert!(seen.iter().all(|head| {
            head.to_ascii_lowercase()
                .contains("x-yvp-app-key: test-key")
        }));
    }

    #[test]
    fn youversion_lists_follow_page_tokens() {
        let (url, seen) = serve(vec![r#"{"next_page_token":"two"}"#, "{}"]);
        let feed = Feed::YouVersion(Client::with_host("test-key", url));
        assert_eq!(feed.images("JHN.1.1-51").unwrap().len(), 2);
        let seen = seen.lock().unwrap();
        assert!(seen[0].contains("passage_id=JHN.1.1-51"));
        assert!(seen[0].contains("page_size=99"));
        assert!(!seen[0].contains("page_token="));
        assert!(seen[1].contains("page_token=two"));
    }
}
