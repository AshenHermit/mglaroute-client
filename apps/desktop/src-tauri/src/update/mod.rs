//! Update payloads and platform backends. Payloads mirror the shared
//! `UpdateInfoSchema` / `UpdateProgressEventSchema` contracts exactly; raw
//! updater errors are mapped to `None` / `Err(())` and never logged, because
//! their text can embed URLs. Updater traffic keeps the active system route:
//! no proxy is forced or bypassed here.

#[cfg(desktop)]
mod desktop;
#[cfg(not(desktop))]
mod mobile;

use serde::Serialize;

/// Event carrying per-chunk download/install progress to the frontend.
pub const EVENT_UPDATE_PROGRESS: &str = "update-progress";

const RELEASE_TAG_PREFIX: &str =
    "https://github.com/AshenHermit/mglaroute-vpn-client/releases/tag/v";

/// Frontend-facing update metadata. camelCase to match `packages/contracts`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
    pub pub_date: Option<String>,
    pub can_install_in_app: bool,
    pub release_url: String,
}

/// Terminal phases of an in-app install; serialized lowercase for the contract.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdatePhase {
    Downloading,
    Installing,
    Done,
}

/// Progress payload emitted through `state::emit` while installing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
    pub phase: UpdatePhase,
    pub received: u64,
    pub total: Option<u64>,
}

/// Human-facing release page for a version announced by the updater.
pub fn release_url(version: &str) -> String {
    format!("{RELEASE_TAG_PREFIX}{version}")
}

/// Only our own version-tag URLs may be opened by the frontend. Returns false
/// for arbitrary hosts, non-HTTPS schemes and an empty version suffix.
pub fn validate_release_url(url: &str) -> bool {
    url.strip_prefix(RELEASE_TAG_PREFIX)
        .is_some_and(|version| !version.is_empty())
}

/// Semver precedence key: numeric core (missing components count as 0) plus
/// optional pre-release identifiers. Build metadata is ignored, per semver.
#[cfg_attr(desktop, allow(dead_code))]
#[derive(PartialEq, Eq)]
enum VersionKey {
    Release(Vec<u64>),
    Pre(Vec<u64>, Vec<PreId>),
}

#[cfg_attr(desktop, allow(dead_code))]
#[derive(PartialEq, Eq)]
enum PreId {
    Num(u64),
    Alpha(String),
}

#[cfg_attr(desktop, allow(dead_code))]
fn parse_version(value: &str) -> Option<VersionKey> {
    let value = value.split('+').next()?;
    // Parse numeric core (1..=3 components), then optional pre-release suffix
    // introduced by `-` (semver) or `.` (dot-suffixed tags like `0.2.16.beta`).
    let mut nums = Vec::with_capacity(3);
    let mut rest = value;
    loop {
        let end = rest.find(|c: char| c == '.' || c == '-' || c == '+').unwrap_or(rest.len());
        let part = &rest[..end];
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        nums.push(part.parse::<u64>().ok()?);
        rest = &rest[end..];
        if rest.starts_with('.') && nums.len() < 3 {
            rest = &rest[1..];
            if rest.is_empty() {
                return None;
            }
        } else {
            break;
        }
    }
    while nums.len() < 3 {
        nums.push(0);
    }
    let pre = match rest.as_bytes().first() {
        Some(b'-') => Some(&rest[1..]),
        Some(b'.') => Some(&rest[1..]),
        None => None,
        Some(b'+') => None,
        Some(_) => return None,
    };
    match pre {
        None => Some(VersionKey::Release(nums)),
        Some(pre) => {
            if pre.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for id in pre.trim_end_matches('+').split('.') {
                if id.is_empty()
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                {
                    return None;
                }
                if id.bytes().all(|b| b.is_ascii_digit()) {
                    ids.push(PreId::Num(id.parse::<u64>().ok()?));
                } else {
                    ids.push(PreId::Alpha(id.to_string()));
                }
            }
            Some(VersionKey::Pre(nums, ids))
        }
    }
}

#[cfg_attr(desktop, allow(dead_code))]
fn cmp_pre(a: &[PreId], b: &[PreId]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = match (x, y) {
            (PreId::Num(x), PreId::Num(y)) => x.cmp(y),
            (PreId::Num(_), PreId::Alpha(_)) => Ordering::Less,
            (PreId::Alpha(_), PreId::Num(_)) => Ordering::Greater,
            (PreId::Alpha(x), PreId::Alpha(y)) => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

/// True when `candidate` is a strictly newer semver release than `current`.
/// Pre-release ordering follows semver (`0.2.16-beta` < `0.2.16`); build
/// metadata is ignored. Malformed versions are never announced.
#[cfg_attr(desktop, allow(dead_code))]
fn is_newer(current: &str, candidate: &str) -> bool {
    let (Some(current), Some(candidate)) = (parse_version(current), parse_version(candidate)) else {
        return false;
    };
    let (cur_core, cur_pre, cand_core, cand_pre) = match (&current, &candidate) {
        (VersionKey::Release(c), VersionKey::Release(n)) => (c, None, n, None),
        (VersionKey::Pre(c, p), VersionKey::Release(n)) => (c, Some(p), n, None),
        (VersionKey::Release(c), VersionKey::Pre(n, p)) => (c, None, n, Some(p)),
        (VersionKey::Pre(c, p), VersionKey::Pre(n, q)) => (c, Some(p), n, Some(q)),
    };
    if cur_core != cand_core {
        return cur_core < cand_core;
    }
    use std::cmp::Ordering;
    let ord = match (cur_pre, cand_pre) {
        (None, None) => Ordering::Equal,
        // A pre-release ranks below its corresponding normal release.
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(a), Some(b)) => cmp_pre(a, b),
    };
    ord == Ordering::Less
}

/// Only allow characters that cannot turn a release tag into a different URL.
#[cfg_attr(desktop, allow(dead_code))]
fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::{is_newer, valid_version};

    #[test]
    fn newer_release_is_detected() {
        assert!(is_newer("0.2.7", "0.2.10"));
        assert!(is_newer("0.2.7", "0.3.0"));
        assert!(is_newer("0.2", "0.2.1"));
    }

    #[test]
    fn same_or_older_release_is_not_announced() {
        assert!(!is_newer("0.2.7", "0.2.7"));
        assert!(!is_newer("0.2.10", "0.2.7"));
        assert!(!is_newer("0.3.0", "0.2.10"));
    }

    #[test]
    fn malformed_versions_are_not_announced() {
        assert!(!is_newer("0.2.7", "not-a-version"));
        assert!(!is_newer("0.2.7", "0.2."));
        assert!(!is_newer("0.2.7", ""));
        assert!(!is_newer("0.2.7", "0.2.8-"));
        assert!(!is_newer("0.2.7", "0.2.8."));
        assert!(!is_newer("0.2.7", "0.2.8-beta..1"));
        assert!(!is_newer("0.2.7", "0.2.16.beta..1"));
        assert!(!valid_version("https://evil.example/v0.3.0"));
        assert!(valid_version("0.2.10"));
        assert!(valid_version("0.2.16-beta.1"));
    }

    #[test]
    fn prerelease_ordering_follows_semver() {
        // Older numeric release sees a newer prerelease.
        assert!(is_newer("0.2.15", "0.2.16-beta"));
        // Prerelease of same core ranks below the final release.
        assert!(is_newer("0.2.16-beta", "0.2.16"));
        assert!(!is_newer("0.2.16", "0.2.16-beta"));
        assert!(is_newer("0.2.16", "0.2.17-beta"));
        // Prerelease sequence ordering.
        assert!(is_newer("0.2.16-alpha", "0.2.16-beta"));
        assert!(is_newer("0.2.16-beta", "0.2.16-beta.1"));
        assert!(is_newer("0.2.16-beta.1", "0.2.16-beta.2"));
        assert!(is_newer("0.2.16-beta.2", "0.2.16-beta.10"));
        assert!(!is_newer("0.2.16-beta.2", "0.2.16-beta.2"));
        assert!(!is_newer("0.2.16-beta", "0.2.16-alpha"));
        // Numeric pre-release ids sort below alphanumeric ones.
        assert!(is_newer("0.2.16-1", "0.2.16-alpha"));
        // Build metadata is ignored.
        assert!(!is_newer("0.2.16+build1", "0.2.16+build2"));
        assert!(is_newer("0.2.15+abc", "0.2.16-beta+def"));
    }

    #[test]
    fn dot_suffixed_prerelease_tags_are_parsed() {
        // `0.2.16.beta` equivalent to `0.2.16-beta`.
        assert!(is_newer("0.2.15", "0.2.16.beta"));
        assert!(is_newer("0.2.16.beta", "0.2.16"));
        assert!(!is_newer("0.2.16", "0.2.16.beta"));
        assert!(is_newer("0.2.16.alpha", "0.2.16.beta"));
        assert!(is_newer("0.2.16.beta.1", "0.2.16.beta.2"));
        assert!(is_newer("0.2.16-beta", "0.2.16.beta.1"));
        assert!(!is_newer("0.2.16.beta", "0.2.16-beta"));
        assert!(!is_newer("0.2.16.beta", "0.2.16.beta"));
        assert!(is_newer("0.2.15+abc", "0.2.16.beta+def"));
    }
}

#[cfg(desktop)]
pub(crate) use desktop::{check, install};
#[cfg(not(desktop))]
pub(crate) use mobile::{check, install};
