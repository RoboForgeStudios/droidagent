use anyhow::Result;
use serde::Deserialize;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Default, Deserialize)]
struct PolicyFile {
    allow_packages: Option<String>,
    deny_packages: Option<String>,
    confirm_packages: Option<String>,
    max_actions_per_minute: Option<usize>,
}

fn parse_csv(s: Option<&str>) -> Vec<String> {
    s.unwrap_or("")
        .split(',')
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

fn matches_any(pkg: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| {
        if let Some(prefix) = p.strip_suffix('*') {
            pkg.starts_with(prefix)
        } else {
            pkg == p
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Deny,
    Confirm,
}

pub struct Policy {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    pub confirm: Vec<String>,
    pub max_rpm: usize,
    timestamps: Mutex<VecDeque<Instant>>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            deny: Vec::new(),
            confirm: Vec::new(),
            max_rpm: 0,
            timestamps: Mutex::new(VecDeque::new()),
        }
    }
}

impl Policy {
    pub fn from_env() -> Self {
        Self {
            allow: parse_csv(std::env::var("DROIDAGENT_ALLOW_PACKAGES").ok().as_deref()),
            deny: parse_csv(std::env::var("DROIDAGENT_DENY_PACKAGES").ok().as_deref()),
            confirm: parse_csv(std::env::var("DROIDAGENT_CONFIRM_PACKAGES").ok().as_deref()),
            max_rpm: std::env::var("DROIDAGENT_MAX_RPM")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            timestamps: Mutex::new(VecDeque::new()),
        }
    }

    pub fn from_toml(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        let pf: PolicyFile = toml::from_str(&raw)?;
        Ok(Self {
            allow: parse_csv(pf.allow_packages.as_deref()),
            deny: parse_csv(pf.deny_packages.as_deref()),
            confirm: parse_csv(pf.confirm_packages.as_deref()),
            max_rpm: pf.max_actions_per_minute.unwrap_or(0),
            timestamps: Mutex::new(VecDeque::new()),
        })
    }

    pub fn check_package(&self, pkg: &str) -> Verdict {
        if matches_any(pkg, &self.deny) {
            return Verdict::Deny;
        }
        if !self.allow.is_empty() && !matches_any(pkg, &self.allow) {
            return Verdict::Deny;
        }
        if matches_any(pkg, &self.confirm) {
            return Verdict::Confirm;
        }
        Verdict::Allow
    }

    pub fn check_rate_limit(&self) -> bool {
        if self.max_rpm == 0 {
            return true;
        }
        let mut q = self.timestamps.lock().unwrap();
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(60);
        while let Some(&front) = q.front() {
            if front < cutoff {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.len() >= self.max_rpm {
            return false;
        }
        q.push_back(now);
        true
    }
}
