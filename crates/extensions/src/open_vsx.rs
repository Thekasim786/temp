//! Finding and downloading extensions from Open VSX, the Eclipse Foundation's registry.
//!
//! Microsoft's Marketplace may be used by Microsoft's products only. Requests go out
//! only when the user searches or installs; they carry the search words or the
//! extension's name and nothing about the user. Everything here blocks: call it off the
//! UI thread.

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use url::Url;

use crate::package::MAX_PACKAGE_BYTES;
use crate::picture::{self, Picture};
use crate::{clean, extension_id};

const SITE: &str = "https://open-vsx.org";
const MAX_ANSWER_BYTES: u64 = 8 * 1024 * 1024;
const MAX_QUERY_CHARS: usize = 200;
/// Results asked for.
const RESULTS: usize = 40;

/// An extension the registry offers.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub publisher: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub version: String,
    pub downloads: u64,
    /// Where its picture is, on the registry itself ([`picture`]).
    pub picture: Option<Url>,
}

impl Found {
    /// As in [`crate::Extension::id`].
    pub fn id(&self) -> String {
        format!("{}.{}", self.publisher, self.name).to_ascii_lowercase()
    }

    /// Its page on the registry, for a browser.
    pub fn page(&self) -> Option<Url> {
        let mut url = Url::parse(SITE).ok()?;
        (url.path_segments_mut().ok()?).extend(["extension", &self.publisher, &self.name]);
        Some(url)
    }
}

#[derive(Deserialize)]
struct SearchAnswer {
    #[serde(default)]
    extensions: Vec<SearchEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchEntry {
    namespace: String,
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    download_count: u64,
    #[serde(default)]
    deprecated: bool,
    #[serde(default)]
    files: Files,
}

#[derive(Deserialize)]
struct Details {
    #[serde(default)]
    files: Files,
}

#[derive(Default, Deserialize)]
struct Files {
    download: Option<String>,
    sha256: Option<String>,
    icon: Option<String>,
}

pub(crate) fn http() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            // Files are served from another host, always over https.
            .https_only(true)
            .max_redirects(3)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .user_agent(concat!("knurl/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    })
}

fn get(url: &Url) -> Result<impl Read + use<>> {
    let answer = http().get(url.as_str()).call().map_err(|err| match err {
        ureq::Error::StatusCode(404) => anyhow::anyhow!("Open VSX does not have it"),
        ureq::Error::StatusCode(429) => {
            anyhow::anyhow!("Open VSX is busy; try again in a minute")
        }
        ureq::Error::StatusCode(code) => anyhow::anyhow!("Open VSX answered with error {code}"),
        err => anyhow::anyhow!("Open VSX can't be reached: {err}"),
    })?;
    Ok(answer.into_body().into_reader())
}

fn get_text(url: &Url) -> Result<String> {
    let mut text = String::new();
    let read = get(url)?
        .take(MAX_ANSWER_BYTES + 1)
        .read_to_string(&mut text)
        .context("the answer of Open VSX can't be read")?;
    if read as u64 > MAX_ANSWER_BYTES {
        bail!("the answer of Open VSX is too large");
    }
    Ok(text)
}

/// The best matches for `query`, or with a `category` ("Themes", "Snippets") the most
/// downloaded ones in it.
pub fn search(query: &str, category: Option<&str>) -> Result<Vec<Found>> {
    let query: String = query.trim().chars().take(MAX_QUERY_CHARS).collect();
    let mut url = Url::parse(SITE)?.join("/api/-/search")?;
    url.query_pairs_mut()
        .append_pair("query", &query)
        .append_pair("size", &RESULTS.to_string());
    if let Some(category) = category {
        url.query_pairs_mut()
            .append_pair("category", category)
            .append_pair("sortBy", "downloadCount");
    }
    parse_search(&get_text(&url)?)
}

fn parse_search(text: &str) -> Result<Vec<Found>> {
    let answer: SearchAnswer =
        serde_json::from_str(text).context("the answer of Open VSX can't be read")?;
    Ok(answer
        .extensions
        .into_iter()
        // A name we would refuse to install is not offered.
        .filter(|e| !e.deprecated && extension_id(&e.namespace, &e.name).is_some())
        .take(RESULTS)
        .map(|e| {
            let shown = clean(e.display_name.as_deref().unwrap_or_default(), 100);
            Found {
                display_name: if shown.is_empty() {
                    e.name.clone()
                } else {
                    shown
                },
                description: clean(e.description.as_deref().unwrap_or_default(), 300),
                version: clean(&e.version, 40),
                downloads: e.download_count,
                picture: own_url(e.files.icon.as_deref()).ok(),
                publisher: e.namespace,
                name: e.name,
            }
        })
        .collect())
}

/// A file address from an answer, if it is one of the registry's own.
fn own_url(text: Option<&str>) -> Result<Url> {
    let url = Url::parse(text.context("Open VSX has no file for it")?)?;
    if url.origin() != Url::parse(SITE)?.origin() {
        bail!("Open VSX points to another site");
    }
    Ok(url)
}

/// The picture of an extension that was found ([`Found::picture`]).
pub fn picture(url: &Url) -> Result<Picture> {
    let mut bytes = Vec::new();
    get(&own_url(Some(url.as_str()))?)?
        // One byte more than allowed is enough to be refused.
        .take(picture::MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("the picture can't be read")?;
    Picture::decode(&bytes)
}

/// Downloads the newest version of `publisher.name` to the new file `to`, and checks it
/// against the checksum the registry states.
pub fn download(publisher: &str, name: &str, to: &Path) -> Result<()> {
    extension_id(publisher, name).context("this is not an extension's name")?;
    let mut url = Url::parse(SITE)?;
    url.path_segments_mut()
        .ok()
        .context("not an address")?
        .extend(["api", publisher, name, "latest"]);
    let details: Details =
        serde_json::from_str(&get_text(&url)?).context("the answer of Open VSX can't be read")?;
    let expected = get_text(&own_url(details.files.sha256.as_deref())?)?;
    let from = get(&own_url(details.files.download.as_deref())?)?;
    receive(from, &expected, to)
}

fn receive(mut from: impl Read, expected: &str, to: &Path) -> Result<()> {
    // Checksum files may name the file after the sum.
    let expected = expected.split_whitespace().next().unwrap_or_default();
    let mut file = File::create_new(to)?;
    let mut sum = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    let mut total = 0;
    loop {
        let n = from.read(&mut buf).context("the download broke off")?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_PACKAGE_BYTES {
            bail!("the extension is too large");
        }
        sum.update(&buf[..n]);
        file.write_all(&buf[..n])?;
    }
    let sum: String = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !sum.eq_ignore_ascii_case(expected) {
        bail!("the download does not match its checksum");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_answers_are_read_and_cleaned() {
        let found = parse_search(
            r#"{"extensions":[
                {"namespace":"a","name":"b","version":"1.0","displayName":"B\u202e!","description":null,"downloadCount":7,
                 "files":{"icon":"https://open-vsx.org/api/a/b/1.0/file/i.png"}},
                {"namespace":"a","name":"c","files":{"icon":"https://evil.example/i.png"}},
                {"namespace":"../x","name":"b"},
                {"namespace":"a","name":"old","deprecated":true}
            ]}"#,
        )
        .unwrap();
        assert_eq!(found.len(), 2);
        assert!(found[0].picture.is_some());
        assert_eq!(found[1].picture, None, "from another site");
        let page = found[0].page().unwrap();
        assert_eq!(page.as_str(), "https://open-vsx.org/extension/a/b");
        assert_eq!(found[0].display_name, "B!");
        assert_eq!(found[0].downloads, 7);
        assert_eq!(found[0].id(), "a.b");
        assert!(parse_search("<html>").is_err());
    }

    #[test]
    fn files_come_from_the_registry_only() {
        assert!(own_url(Some("https://open-vsx.org/api/a/b/1/file/x.vsix")).is_ok());
        for bad in [
            Some("http://open-vsx.org/x"),
            Some("https://open-vsx.org.evil.example/x"),
            Some("file:///c:/x"),
            None,
        ] {
            assert!(own_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_download_must_match_its_checksum() {
        let dir = std::env::temp_dir().join(format!("knurl-vsx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let abc = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  abc.vsix\n";
        assert!(receive(&b"abc"[..], abc, &dir.join("good")).is_ok());
        assert!(receive(&b"abd"[..], abc, &dir.join("bad")).is_err());
        assert!(receive(&b"abc"[..], "", &dir.join("none")).is_err());
        // Never written over something that is there.
        assert!(receive(&b"abc"[..], abc, &dir.join("good")).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
