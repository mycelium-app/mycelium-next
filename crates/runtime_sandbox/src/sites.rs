use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::settings::{Internet, OtherSites, SiteRule};

/// The only port where `nono` always looks inside a connection, and so can tell
/// reading from writing.
const READ_ONLY_PORT: u16 = 443;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Ask,
    /// No rule opens it, but the local network rule still may.
    Deny,
    /// A rule for this site closes it.
    Never,
}

/// Which sites on the internet the sandbox may reach.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Sites {
    pub internet: Internet,
    pub rules: BTreeMap<String, SiteRule>,
    pub other: OtherSites,
    /// Needed by the harness or by a command rule.
    pub needed: BTreeSet<String>,
}

impl Sites {
    pub fn verdict(&self, host: &str, port: u16) -> Verdict {
        let listed = self.internet == Internet::Listed;
        let rule = if listed { self.rule(host) } else { None };
        let unclear = rule == Some(SiteRule::ReadOnly) && port != READ_ONLY_PORT;
        if rule == Some(SiteRule::Deny) || unclear {
            return Verdict::Never;
        }

        if self.needed.iter().any(|site| matches(site, host)) {
            return Verdict::Allow;
        }

        match (self.internet, rule) {
            (Internet::Any, _) | (Internet::Listed, Some(_)) => Verdict::Allow,
            (Internet::Listed, None) if self.other == OtherSites::Ask => Verdict::Ask,
            _ => Verdict::Deny,
        }
    }

    /// Whether a rule closes `host` or opens it only for reading.
    pub fn limits(&self, host: &str) -> bool {
        self.internet == Internet::Listed
            && matches!(self.rule(host), Some(SiteRule::ReadOnly | SiteRule::Deny))
    }

    /// The strictest rule for `host`.
    fn rule(&self, host: &str) -> Option<SiteRule> {
        self.rules
            .iter()
            .filter(|(site, _)| matches(site, host))
            .map(|(_, rule)| *rule)
            .max_by_key(|rule| match rule {
                SiteRule::Allow => 0,
                SiteRule::ReadOnly => 1,
                SiteRule::Deny => 2,
            })
    }
}

fn matches(site: &str, host: &str) -> bool {
    match site.strip_prefix("*.") {
        Some(parent) => host
            .strip_suffix(parent)
            .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.')),
        None => site == host,
    }
}

/// Whether `site` is a host name as `matches` compares them, with at most one
/// `*.` in front.
pub fn is_valid(site: &str) -> bool {
    let name = site.strip_prefix("*.").unwrap_or(site);
    let allowed = |letter: char| {
        letter.is_ascii_lowercase() || letter.is_ascii_digit() || matches!(letter, '-' | '.' | '_')
    };

    !name.is_empty() && !name.starts_with('.') && !name.ends_with('.') && name.chars().all(allowed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sites(internet: Internet, other: OtherSites) -> Sites {
        let rules = [
            ("docs.example.com", SiteRule::Allow),
            ("*.example.org", SiteRule::ReadOnly),
            ("bad.example.org", SiteRule::Deny),
        ];

        Sites {
            internet,
            rules: rules.map(|(site, rule)| (site.to_owned(), rule)).into(),
            other,
            needed: ["api.example.net".to_owned()].into(),
        }
    }

    #[test]
    fn a_listed_site_follows_its_rule_and_the_rest_are_asked_about() {
        let sites = sites(Internet::Listed, OtherSites::Ask);

        assert_eq!(sites.verdict("docs.example.com", 8443), Verdict::Allow);
        assert_eq!(sites.verdict("www.example.org", 443), Verdict::Allow);
        assert_eq!(sites.verdict("example.org", 443), Verdict::Ask);
        assert_eq!(sites.verdict("evil-example.org", 443), Verdict::Ask);
        assert_eq!(sites.verdict("bad.example.org", 443), Verdict::Never);
        assert_eq!(sites.verdict("api.example.net", 443), Verdict::Allow);
    }

    #[test]
    fn a_read_only_site_is_closed_where_writing_cannot_be_told_apart() {
        let mut sites = sites(Internet::Listed, OtherSites::Ask);
        sites.needed.insert("www.example.org".to_owned());

        assert_eq!(sites.verdict("www.example.org", 443), Verdict::Allow);
        assert_eq!(sites.verdict("www.example.org", 80), Verdict::Never);
        assert_eq!(sites.verdict("www.example.org", 8080), Verdict::Never);
    }

    #[test]
    fn with_the_internet_off_only_needed_sites_are_open() {
        let sites = sites(Internet::Off, OtherSites::Ask);

        assert_eq!(sites.verdict("docs.example.com", 443), Verdict::Deny);
        assert_eq!(sites.verdict("api.example.net", 443), Verdict::Allow);
    }

    #[test]
    fn only_plain_host_names_are_valid_sites() {
        for site in ["example.com", "*.example.com", "192.0.2.1", "a-b_c.example"] {
            assert!(is_valid(site), "{site}");
        }

        for site in [
            "",
            "*",
            "*.",
            "Example.com",
            "https://example.com",
            "example.com:443",
            "a.*.example.com",
            "example.com.",
            "example.com/path",
        ] {
            assert!(!is_valid(site), "{site}");
        }
    }
}
