//! The version of a release of Runtime.

/// What a program says that was built without a version. It never updates itself.
pub const DEVELOPMENT: &str = "0.0.0";

/// The version of the release that this program is built for, or [`DEVELOPMENT`].
///
/// Only the root of a program uses it, and hands the version on. Cargo compiles
/// a crate that uses it again for every release, with all that depend on it.
#[macro_export]
macro_rules! release_version {
    () => {
        match ::core::option_env!("MYCELIUM_RUNTIME_VERSION") {
            Some(version) => version,
            None => $crate::version::DEVELOPMENT,
        }
    };
}

/// Whether `version` comes after `than`. False if one of them is not a version,
/// and if `than` is [`DEVELOPMENT`].
pub fn is_newer(version: &str, than: &str) -> bool {
    match (numbers(version), numbers(than)) {
        (Some(version), Some(than_numbers)) => than != DEVELOPMENT && version > than_numbers,
        _ => false,
    }
}

/// `None` if it is not the version of a release, such as `1.0.0-rc.1`.
pub fn numbers(version: &str) -> Option<[u64; 3]> {
    let is_plain = version.bytes().all(|it| it.is_ascii_digit() || it == b'.');
    let parts = version.split('.').map(|part| part.parse().ok());
    let parts: Vec<u64> = parts.collect::<Option<_>>()?;
    parts.try_into().ok().filter(|_| is_plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_number() {
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(!is_newer("0.9.0", "0.9.0"));
        assert!(!is_newer("0.8.9", "0.9.0"));
        for unclear in ["", "0.9", "v0.9.1", "+1.0.0", "1.0.0-rc.1", "../../1.0.0"] {
            assert!(!is_newer(unclear, "0.9.0"), "{unclear}");
        }
    }

    #[test]
    fn nothing_is_newer_than_a_development_build() {
        assert!(!is_newer("0.10.0", DEVELOPMENT));
    }
}
