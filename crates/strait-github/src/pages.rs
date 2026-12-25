// SPDX-FileCopyrightText: The Strait contributors
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The pages of GitHub's objects: the URL of each kind, and the object a URL is the page of
//! (GH-39, ENG-43).

use strait_sdk::protocol::{ObjectPath, RepositoryPath};
use strait_sdk::request::path_segments;
use url::Url;

use crate::endpoints::Endpoints;

/// An object's page on the forge.
pub(crate) fn url_of(endpoints: &Endpoints, object: &ObjectPath) -> Url {
    match object {
        ObjectPath::Repository { owner, name } => endpoints.repository_page(&RepositoryPath {
            owner: owner.clone(),
            name: name.clone(),
        }),
        ObjectPath::Issue { repository, number } => endpoints.issue_page(repository, *number),
        ObjectPath::Comment {
            repository,
            number,
            key,
        } => {
            let mut page = endpoints.issue_page(repository, *number);
            page.set_fragment(Some(&format!("issuecomment-{key}")));
            page
        }
        // A tag's name may hold a `/`, which stays one in its page's path.
        ObjectPath::Release { repository, tag } => endpoints.under(
            repository,
            ["releases", "tag"].into_iter().chain(tag.split('/')),
        ),
        ObjectPath::Asset {
            repository,
            tag,
            name,
        } => endpoints.under(
            repository,
            ["releases", "download"]
                .into_iter()
                .chain(tag.split('/'))
                .chain([name.as_str()]),
        ),
        ObjectPath::Commit { repository, sha } => endpoints.under(repository, ["commit", sha]),
        ObjectPath::Blob {
            repository,
            path,
            first_line,
            last_line,
            ..
        } => {
            let mut page = endpoints.under(repository, ["blob"].into_iter().chain(path.split('/')));
            let lines = first_line.map(|first| match last_line {
                Some(last) => format!("L{first}-L{last}"),
                None => format!("L{first}"),
            });
            page.set_fragment(lines.as_deref());
            page
        }
        ObjectPath::Tree {
            repository, path, ..
        } => endpoints.under(repository, ["tree"].into_iter().chain(path.split('/'))),
        ObjectPath::Account { login } => endpoints.profile(login),
        ObjectPath::Team { organization, team } => endpoints.team(organization, team),
    }
}

/// The object `url` is the page of on the forge whose web root is `web`, when it is one a
/// replica can hold: an issue, one of its comments, a release, a commit, a file or a
/// directory. A query changes how a page shows and not what it shows. None for any other
/// page, a pull request's included, which no replica holds, and an asset's download, whose
/// URL stays as it is (ENG-43).
pub(crate) fn object(url: &Url, web: &Url) -> Option<ObjectPath> {
    let segments = segments_under(url, web)?;
    let [owner, name, page, rest @ ..] = segments.as_slice() else {
        return None;
    };
    let repository = RepositoryPath {
        owner: owner.clone(),
        name: name.clone(),
    };
    let fragment = url.fragment().unwrap_or_default();
    match (page.as_str(), rest) {
        ("issues", [number]) => {
            let number = digits(number)?;
            let comment = fragment
                .strip_prefix("issuecomment-")
                .filter(|key| digits(key).is_some());
            Some(match comment {
                Some(key) => ObjectPath::Comment {
                    repository,
                    number,
                    key: key.to_string(),
                },
                None => ObjectPath::Issue { repository, number },
            })
        }
        ("releases", [page, tag @ ..]) if page == "tag" && !tag.is_empty() => {
            Some(ObjectPath::Release {
                repository,
                tag: tag.join("/"),
            })
        }
        ("commit", [sha]) if is_sha(sha) => Some(ObjectPath::Commit {
            repository,
            sha: sha.clone(),
        }),
        ("blob", [_, _, ..]) => {
            let (first_line, last_line) = lines(fragment);
            Some(ObjectPath::Blob {
                repository,
                path: rest.join("/"),
                revision: None,
                first_line,
                last_line,
            })
        }
        ("tree", [_, ..]) => Some(ObjectPath::Tree {
            repository,
            path: rest.join("/"),
            revision: None,
        }),
        _ => None,
    }
}

/// The segments of `url`'s path under `root`, each decoded; none for a URL that isn't there.
pub(crate) fn segments_under(url: &Url, root: &Url) -> Option<Vec<String>> {
    fn host(url: &Url) -> Option<&str> {
        let host = url.host_str()?;
        Some(host.strip_prefix("www.").unwrap_or(host))
    }
    if !matches!(url.scheme(), "http" | "https")
        || host(url) != host(root)
        || url.port() != root.port()
    {
        return None;
    }
    let under = path_segments(url);
    let under = under.strip_prefix(path_segments(root).as_slice())?;
    Some(under.to_vec())
}

/// A number written in digits alone.
pub(crate) fn digits(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    digits.then(|| text.parse().ok()).flatten()
}

/// Whether `text` is a commit's id, whole in either object format, or abbreviated.
fn is_sha(text: &str) -> bool {
    (7..=64).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The lines a file's fragment points at: `L3`, or `L3-L5`, each with a column or not.
fn lines(fragment: &str) -> (Option<u64>, Option<u64>) {
    let line = |text: &str| {
        let line = text.strip_prefix('L')?;
        digits(line.split_once('C').map_or(line, |(line, _)| line))
    };
    match fragment.split_once('-') {
        Some((first, last)) => match (line(first), line(last)) {
            (Some(first), Some(last)) => (Some(first), Some(last)),
            _ => (None, None),
        },
        None => (line(fragment), None),
    }
}
