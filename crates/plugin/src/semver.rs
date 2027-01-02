//! Semantic versions and requirements used by plugin manifests (SPEC §14.2).

use std::cmp::Ordering;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreIdent {
    Numeric(u64),
    Alpha(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreIdent>,
    pub build: Vec<String>,
}

impl Version {
    pub fn parse(text: &str) -> Result<Version, String> {
        let text = text.trim();
        let (core_and_pre, build) = match text.split_once('+') {
            Some((a, b)) => (a, Some(b)),
            None => (text, None),
        };
        let (core, pre_str) = match core_and_pre.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (core_and_pre, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() != 3 {
            return Err(format!("invalid semantic version '{}': expected MAJOR.MINOR.PATCH", text));
        }
        let parse_num = |s: &str| -> Result<u64, String> {
            if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("invalid semantic version '{}': non-numeric component '{}'", text, s));
            }
            if s.len() > 1 && s.starts_with('0') {
                return Err(format!("invalid semantic version '{}': leading zero in '{}'", text, s));
            }
            s.parse::<u64>()
                .map_err(|_| format!("invalid semantic version '{}': component out of range", text))
        };
        let major = parse_num(parts[0])?;
        let minor = parse_num(parts[1])?;
        let patch = parse_num(parts[2])?;
        let mut pre = Vec::new();
        if let Some(pre_part) = pre_str {
            if pre_part.is_empty() {
                return Err(format!("invalid semantic version '{}': empty pre-release", text));
            }
            for ident in pre_part.split('.') {
                if ident.is_empty() {
                    return Err(format!("invalid semantic version '{}': empty pre-release identifier", text));
                }
                if ident.chars().all(|c| c.is_ascii_digit()) {
                    if ident.len() > 1 && ident.starts_with('0') {
                        return Err(format!("invalid semantic version '{}': leading zero in pre-release", text));
                    }
                    let n = ident
                        .parse::<u64>()
                        .map_err(|_| format!("invalid semantic version '{}': pre-release number out of range", text))?;
                    pre.push(PreIdent::Numeric(n));
                } else if ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    pre.push(PreIdent::Alpha(ident.to_string()));
                } else {
                    return Err(format!("invalid semantic version '{}': invalid pre-release identifier '{}'", text, ident));
                }
            }
        }
        let mut build_parts = Vec::new();
        if let Some(build) = build {
            if build.is_empty() {
                return Err(format!("invalid semantic version '{}': empty build metadata", text));
            }
            for ident in build.split('.') {
                if ident.is_empty() || !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                    return Err(format!("invalid semantic version '{}': invalid build metadata '{}'", text, ident));
                }
                build_parts.push(ident.to_string());
            }
        }
        Ok(Version { major, minor, patch, pre, build: build_parts })
    }

    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Version { major, minor, patch, pre: Vec::new(), build: Vec::new() }
    }

    pub fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    fn cmp_precedence(&self, other: &Version) -> Ordering {
        self.major
            .cmp(&other.major)
            .then(self.minor.cmp(&other.minor))
            .then(self.patch.cmp(&other.patch))
            .then_with(|| cmp_pre(&self.pre, &other.pre))
    }
}

fn cmp_pre(a: &[PreIdent], b: &[PreIdent]) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        _ => {}
    }
    for (x, y) in a.iter().zip(b.iter()) {
        let ord = match (x, y) {
            (PreIdent::Numeric(nx), PreIdent::Numeric(ny)) => nx.cmp(ny),
            (PreIdent::Numeric(_), PreIdent::Alpha(_)) => Ordering::Less,
            (PreIdent::Alpha(_), PreIdent::Numeric(_)) => Ordering::Greater,
            (PreIdent::Alpha(sx), PreIdent::Alpha(sy)) => sx.cmp(sy),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_precedence(other)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (i, ident) in self.pre.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                match ident {
                    PreIdent::Numeric(n) => write!(f, "{}", n)?,
                    PreIdent::Alpha(s) => f.write_str(s)?,
                }
            }
        }
        if !self.build.is_empty() {
            f.write_str("+")?;
            for (i, ident) in self.build.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                f.write_str(ident)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Caret,
    Tilde,
    Exact,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Comparator {
    op: Op,
    version: Version,
}

/// A semantic-version requirement: comma-separated comparators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionReq {
    raw: String,
    comparators: Vec<Comparator>,
}

impl VersionReq {
    pub fn parse(text: &str) -> Result<VersionReq, String> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("empty version requirement".to_string());
        }
        let mut comparators = Vec::new();
        for part in trimmed.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(format!("invalid version requirement '{}'", text));
            }
            let (op, rest) = if let Some(r) = part.strip_prefix(">=") {
                (Op::Gte, r.trim())
            } else if let Some(r) = part.strip_prefix("<=") {
                (Op::Lte, r.trim())
            } else if let Some(r) = part.strip_prefix('>') {
                (Op::Gt, r.trim())
            } else if let Some(r) = part.strip_prefix('<') {
                (Op::Lt, r.trim())
            } else if let Some(r) = part.strip_prefix('^') {
                (Op::Caret, r.trim())
            } else if let Some(r) = part.strip_prefix('~') {
                (Op::Tilde, r.trim())
            } else if let Some(r) = part.strip_prefix('=') {
                (Op::Exact, r.trim())
            } else {
                (Op::Caret, part)
            };
            let (version, _partial_components) = parse_partial_version(rest, text)?;
            comparators.push(Comparator { op, version });
        }
        Ok(VersionReq { raw: trimmed.to_string(), comparators })
    }

    pub fn matches(&self, version: &Version) -> bool {
        if version.is_prerelease() {
            let same_core_prerelease_mentioned = self.comparators.iter().any(|c| {
                c.version.is_prerelease()
                    && c.version.major == version.major
                    && c.version.minor == version.minor
                    && c.version.patch == version.patch
            });
            if !same_core_prerelease_mentioned {
                return false;
            }
        }
        self.comparators.iter().all(|c| comparator_matches(c, version))
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

fn parse_partial_version(text: &str, whole: &str) -> Result<(Version, usize), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("invalid version requirement '{}'", whole));
    }
    let (core_and_pre, build) = match text.split_once('+') {
        Some((a, b)) => (a, Some(b)),
        None => (text, None),
    };
    let (core, pre) = match core_and_pre.split_once('-') {
        Some((a, b)) => (a, Some(b)),
        None => (core_and_pre, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.is_empty() || parts.len() > 3 {
        return Err(format!("invalid version requirement '{}': bad version '{}'", whole, text));
    }
    for p in &parts {
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("invalid version requirement '{}': bad version '{}'", whole, text));
        }
    }
    let numeric = |idx: usize| -> u64 {
        parts.get(idx).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0)
    };
    let major = numeric(0);
    let minor = numeric(1);
    let patch = numeric(2);
    let full = if let Some(pre) = pre {
        Version::parse(&format!("{}.{}.{}-{}", major, minor, patch, pre))?
    } else if let Some(build) = build {
        Version::parse(&format!("{}.{}.{}+{}", major, minor, patch, build))?
    } else {
        Version::new(major, minor, patch)
    };
    Ok((full, parts.len()))
}

fn comparator_matches(c: &Comparator, v: &Version) -> bool {
    let base = &c.version;
    let ord = v.cmp_precedence(base);
    match c.op {
        Op::Exact => {
            // Build metadata ignored for equality; partial components zero-filled.
            ord == Ordering::Equal
        }
        Op::Gt => ord == Ordering::Greater,
        Op::Gte => ord != Ordering::Less,
        Op::Lt => ord == Ordering::Less,
        Op::Lte => ord != Ordering::Greater,
        Op::Caret => {
            if ord == Ordering::Less {
                return false;
            }
            let upper = if base.major > 0 {
                Version::new(base.major + 1, 0, 0)
            } else if base.minor > 0 {
                Version::new(0, base.minor + 1, 0)
            } else {
                Version::new(0, 0, base.patch + 1)
            };
            v.cmp_precedence(&upper) == Ordering::Less
        }
        Op::Tilde => {
            if ord == Ordering::Less {
                return false;
            }
            let upper = Version::new(base.major, base.minor + 1, 0);
            v.cmp_precedence(&upper) == Ordering::Less
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_match_caret() {
        let req = VersionReq::parse(">=0.2, <0.3").unwrap();
        assert!(req.matches(&Version::parse("0.2.0").unwrap()));
        assert!(req.matches(&Version::parse("0.2.9").unwrap()));
        assert!(!req.matches(&Version::parse("0.3.0").unwrap()));
        let req = VersionReq::parse("1.2").unwrap();
        assert!(req.matches(&Version::parse("1.9.0").unwrap()));
        assert!(!req.matches(&Version::parse("2.0.0").unwrap()));
        let req = VersionReq::parse("^0.2.3").unwrap();
        assert!(req.matches(&Version::parse("0.2.9").unwrap()));
        assert!(!req.matches(&Version::parse("0.3.0").unwrap()));
    }

    #[test]
    fn prerelease_requires_same_core_mention() {
        let req = VersionReq::parse("^1.0").unwrap();
        assert!(!req.matches(&Version::parse("1.1.0-beta.1").unwrap()));
        let req = VersionReq::parse(">=1.1.0-beta.1, <1.2").unwrap();
        assert!(req.matches(&Version::parse("1.1.0-beta.2").unwrap()));
        assert!(!req.matches(&Version::parse("1.2.0-beta.1").unwrap()));
    }
}
