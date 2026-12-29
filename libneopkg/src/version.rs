//! Minimal SemVer 2.0 and Cargo-style version requirements.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

/// One package version (`major.minor.patch[-pre]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => {
                if p.is_empty()
                    || !p
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                {
                    return None;
                }
                (c, Some(p.to_string()))
            }
            None => (text, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = match parts.next() {
            Some(v) => v.parse::<u32>().ok()?,
            None => 0,
        };
        let patch = match parts.next() {
            Some(v) => v.parse::<u32>().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }

    fn precedence(&self) -> (u64, u64, u64) {
        (self.major as u64, self.minor as u64, self.patch as u64)
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.precedence().cmp(&other.precedence()) {
            Ordering::Equal => match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            },
            ord => ord,
        }
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// One comparator inside a [`VersionReq`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparator {
    pub op: Op,
    pub version: Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Exact,
    Ge,
    Gt,
    Le,
    Lt,
    Caret,
    Tilde,
}

/// Conjunction of comparators (`>=1.0, <2.0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionReq {
    pub comparators: Vec<Comparator>,
    pub any: bool,
}

impl VersionReq {
    pub fn any() -> Self {
        VersionReq {
            comparators: Vec::new(),
            any: true,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text == "*" {
            return Some(Self::any());
        }
        let mut comparators = Vec::new();
        for raw in text.split(',') {
            let part = raw.trim();
            if part.is_empty() {
                return None;
            }
            if part == "*" {
                continue;
            }
            let (op, rest) = if let Some(v) = part.strip_prefix(">=") {
                (Op::Ge, v)
            } else if let Some(v) = part.strip_prefix("<=") {
                (Op::Le, v)
            } else if let Some(v) = part.strip_prefix('>') {
                (Op::Gt, v)
            } else if let Some(v) = part.strip_prefix('<') {
                (Op::Lt, v)
            } else if let Some(v) = part.strip_prefix('=') {
                (Op::Exact, v)
            } else if let Some(v) = part.strip_prefix('^') {
                (Op::Caret, v)
            } else if let Some(v) = part.strip_prefix('~') {
                (Op::Tilde, v)
            } else {
                (Op::Caret, part)
            };
            let version = Version::parse(rest.trim())?;
            comparators.push(Comparator { op, version });
        }
        Some(VersionReq {
            comparators,
            any: false,
        })
    }

    pub fn matches(&self, version: &Version) -> bool {
        if self.any {
            return true;
        }
        self.comparators.iter().all(|c| matches_one(c, version))
    }
}

fn matches_one(c: &Comparator, v: &Version) -> bool {
    match c.op {
        Op::Exact => v.precedence() == c.version.precedence() && v.pre == c.version.pre,
        Op::Ge => v >= &c.version,
        Op::Gt => v > &c.version,
        Op::Le => v <= &c.version,
        Op::Lt => v < &c.version,
        Op::Caret => {
            if v < &c.version {
                return false;
            }
            let upper = if c.version.major > 0 {
                Version {
                    major: c.version.major + 1,
                    minor: 0,
                    patch: 0,
                    pre: None,
                }
            } else if c.version.minor > 0 {
                Version {
                    major: 0,
                    minor: c.version.minor + 1,
                    patch: 0,
                    pre: None,
                }
            } else {
                Version {
                    major: 0,
                    minor: 0,
                    patch: c.version.patch + 1,
                    pre: None,
                }
            };
            v < &upper
        }
        Op::Tilde => {
            if v < &c.version {
                return false;
            }
            let upper = Version {
                major: c.version.major,
                minor: c.version.minor + 1,
                patch: 0,
                pre: None,
            };
            v < &upper
        }
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.any {
            return write!(f, "*");
        }
        for (i, c) in self.comparators.iter().enumerate() {
            if i > 0 {
                write!(f, ", ")?;
            }
            let op = match c.op {
                Op::Exact => "=",
                Op::Ge => ">=",
                Op::Gt => ">",
                Op::Le => "<=",
                Op::Lt => "<",
                Op::Caret => "^",
                Op::Tilde => "~",
            };
            write!(f, "{op}{}", c.version)?;
        }
        Ok(())
    }
}
