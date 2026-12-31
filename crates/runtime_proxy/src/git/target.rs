//! What a request of Git is for, from its address alone.

use hyper::{Method, Uri};
use runtime_proxy::messages::git::Files;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    ListForFetch,
    Fetch,
    ListForPush,
    Push,
    /// Asks where files of LFS are.
    FindFiles,
    Download(Files),
    Upload(Files),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Target<'a> {
    pub kind: Kind,
    /// As it was asked for.
    pub path: &'a str,
    /// Without `.git`.
    pub repository: &'a str,
}

const FILES: &str = "/gitlab-lfs/objects/";

/// `None` for whatever is not passed on.
pub fn target<'a>(method: &Method, address: &'a Uri) -> Option<Target<'a>> {
    let path = address.path();
    let is_plain = path
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-+~".contains(&byte));
    let has_dots = path.split('/').any(|part| part == "." || part == "..");
    if !is_plain || has_dots || path.contains("//") {
        return None;
    }

    let get = *method == Method::GET;
    let post = *method == Method::POST;
    let (repository, kind) = match address.query() {
        Some("service=git-upload-pack") if get => {
            (path.strip_suffix("/info/refs")?, Kind::ListForFetch)
        }
        Some("service=git-receive-pack") if get => {
            (path.strip_suffix("/info/refs")?, Kind::ListForPush)
        }
        None if post => {
            let end = |ending| path.strip_suffix(ending);
            if let Some(repository) = end("/git-upload-pack") {
                (repository, Kind::Fetch)
            } else if let Some(repository) = end("/git-receive-pack") {
                (repository, Kind::Push)
            } else {
                (end("/info/lfs/objects/batch")?, Kind::FindFiles)
            }
        }
        None | Some("download_mode=proxy") => {
            let (repository, file) = path.rsplit_once(FILES)?;
            let (id, size) = match file.split_once('/') {
                Some((id, size)) => (id, Some(size.parse().ok()?)),
                None => (file, None),
            };
            let is_id = id.len() == 64 && id.bytes().all(|digit| digit.is_ascii_hexdigit());
            let files = Files {
                count: 1,
                bytes: size,
            };
            let kind = match *method {
                Method::GET => Kind::Download(files),
                Method::PUT if address.query().is_none() => Kind::Upload(files),
                _ => return None,
            };

            (is_id.then_some(repository)?, kind)
        }
        Some(_) => return None,
    };
    let repository = repository.strip_suffix(".git").unwrap_or(repository);
    let is_named = repository.len() > 1 && !repository.ends_with('/');

    is_named.then_some(Target {
        kind,
        path,
        repository,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn kind(method: Method, address: &str) -> Option<Kind> {
        let address: Uri = address.parse().unwrap();
        let target = target(&method, &address)?;
        assert_eq!(target.repository, "/sam/harvest");

        Some(target.kind)
    }

    #[test]
    fn a_repository_has_one_name_with_and_without_its_ending() {
        for start in ["/sam/harvest", "/sam/harvest.git"] {
            let list = format!("{start}/info/refs?service=git-upload-pack");
            assert_eq!(kind(Method::GET, &list), Some(Kind::ListForFetch));
            let list = format!("{start}/info/refs?service=git-receive-pack");
            assert_eq!(kind(Method::GET, &list), Some(Kind::ListForPush));
            let fetch = format!("{start}/git-upload-pack");
            assert_eq!(kind(Method::POST, &fetch), Some(Kind::Fetch));
            let push = format!("{start}/git-receive-pack");
            assert_eq!(kind(Method::POST, &push), Some(Kind::Push));
            let files = format!("{start}/info/lfs/objects/batch");
            assert_eq!(kind(Method::POST, &files), Some(Kind::FindFiles));
        }
    }

    #[test]
    fn a_file_says_its_size_if_its_address_has_it() {
        let file = format!("/sam/harvest.git/gitlab-lfs/objects/{}", "a1".repeat(32));
        let files = |bytes| Files { count: 1, bytes };
        assert_eq!(kind(Method::GET, &file), Some(Kind::Download(files(None))));
        assert_eq!(
            kind(Method::PUT, &format!("{file}/12")),
            Some(Kind::Upload(files(Some(12))))
        );
        let whole = format!("{file}?download_mode=proxy");
        assert_eq!(kind(Method::GET, &whole), Some(Kind::Download(files(None))));
        assert_eq!(kind(Method::PUT, &format!("{file}/12?x=1")), None);
        assert_eq!(kind(Method::DELETE, &file), None);
        assert_eq!(kind(Method::PUT, &format!("{file}/12/authorize")), None);
    }

    #[test]
    fn anything_else_is_not_passed_on() {
        for (method, address) in [
            (Method::GET, "/sam/harvest"),
            (Method::GET, "/sam/harvest/info/refs"),
            (Method::GET, "/sam/harvest/info/refs?service=other"),
            (
                Method::GET,
                "/sam/harvest/info/refs?service=git-upload-pack&private_token=x",
            ),
            (Method::GET, "/sam/harvest/git-upload-pack"),
            (Method::POST, "/sam/harvest/git-upload-pack?x=1"),
            (Method::POST, "/api/v4/projects"),
            (Method::POST, "/sam/harvest/info/lfs/locks/verify"),
            (Method::GET, "/sam/../info/refs?service=git-upload-pack"),
            (Method::GET, "/sam/%2e%2e/info/refs?service=git-upload-pack"),
            (Method::GET, "//info/refs?service=git-upload-pack"),
            (Method::GET, "/info/refs?service=git-upload-pack"),
            (Method::GET, "/.git/info/refs?service=git-upload-pack"),
        ] {
            assert_eq!(kind(method, address), None, "{address}");
        }
    }
}
