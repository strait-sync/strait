// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! For this crate's tests: forges of this machine that answer as a test says, and the
//! instances file that names them.

use std::path::PathBuf;
use std::sync::Arc;

use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// The URL of a forge that answers each request what `answer` makes of its first line, a status
/// and the headers after it, with an empty object; or never, where that is nothing.
pub async fn forge(answer: fn(&str) -> Option<&'static str>) -> String {
    serving(move |asked| answer(asked).map(|head| (head.to_string(), "{}".to_string()))).await
}

/// The same, whose answers have a body of their own.
pub async fn serving(
    answer: impl Fn(&str) -> Option<(String, String)> + Send + Sync + 'static,
) -> String {
    let answer = Arc::new(answer);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                let (mut first, mut length) = (String::new(), 0);
                stream.read_line(&mut first).await.unwrap();
                loop {
                    let mut line = String::new();
                    stream.read_line(&mut line).await.unwrap();
                    let line = line.trim().to_ascii_lowercase();
                    if let Some(size) = line.strip_prefix("content-length:") {
                        length = size.trim().parse().unwrap();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                stream.read_exact(&mut vec![0; length]).await.unwrap();
                let Some((head, body)) = answer(&first) else {
                    return std::future::pending().await;
                };
                let answer = format!(
                    "HTTP/1.1 {head}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(answer.as_bytes()).await.unwrap();
            });
        }
    });
    url
}

/// An instances file with a subject on each of these forges, by its name, its kind and its URL;
/// and the directory it is in.
pub fn instances(forges: &[(&str, &str, &str)]) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "a-token-of-no-one").unwrap();
    let forges = forges.iter().map(|(name, kind, url)| {
        format!(
            "[instances.{name}]\nkind = {kind:?}\nurl = {url:?}\nbackoff = {{ initial = \"1s\", max = \"1s\" }}\n\
             [credentials.{name}]\ninstance = {name:?}\nkind = \"token\"\ntoken_file = {token:?}\n\
             [subjects.{name}]\ncredential = {name:?}\nnamespace = \"kit\"\n"
        )
    });
    let file = dir.path().join("instances.toml");
    std::fs::write(&file, forges.collect::<String>()).unwrap();
    (dir, file)
}
