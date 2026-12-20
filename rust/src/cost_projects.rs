//! Tokens per local project and day for `cost --json`. Project names only, never paths.
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Project id -> (display name, day -> tokens).
#[derive(Debug, Default)]
pub struct ProjectDays(BTreeMap<String, (String, BTreeMap<String, u64>)>);

impl ProjectDays {
    /// Per-file day sums of the Codex scan that produced the report: no second
    /// read of the rollouts, and forks counted as the report counts them. Only
    /// each file's first line is read, for its `cwd`. Empty while the scan is
    /// still catching up: the report can then be marked complete although these
    /// files are not, and a project would show too few tokens.
    pub(crate) fn from_codex_cache(
        cache: &crate::core::CostUsageCache,
        summary: &crate::cost_scanner::CostSummary,
    ) -> Self {
        let day = |date: Option<chrono::NaiveDate>| date.map(|d| d.format("%Y-%m-%d").to_string());
        let (start, end) = (day(summary.period_start), day(summary.period_end));
        let mut projects = Self::default();
        if cache.codex_scan_incomplete {
            return projects;
        }
        let home = dirs::home_dir();
        let mut roots = HashMap::new();
        for (path, file) in &cache.files {
            let days: Vec<(&String, u64)> = file
                .days
                .iter()
                .filter(|(day, _)| {
                    start.as_ref().is_none_or(|s| *day >= s)
                        && end.as_ref().is_none_or(|e| *day <= e)
                })
                .map(|(day, models)| {
                    let count = |v: Option<&i64>| v.map_or(0, |n| (*n).max(0).unsigned_abs());
                    let tokens = models
                        .values()
                        .map(|v| count(v.first()) + count(v.get(2)))
                        .sum();
                    (day, tokens)
                })
                .filter(|(_, tokens)| *tokens > 0)
                .collect();
            if days.is_empty() {
                continue;
            }
            let cwd = crate::codex_workspaces::rollout_session_id(Path::new(path))
                .and_then(|(_, cwd)| cwd)
                .filter(|cwd| !cwd.trim().is_empty());
            let project = cwd.map(|path| {
                roots
                    .entry(path)
                    .or_insert_with_key(|cwd| {
                        codex_root(cwd, home.as_deref()).unwrap_or_else(|| cwd.clone())
                    })
                    .as_str()
            });
            for (day, tokens) in days {
                projects.add(project, day, tokens);
            }
        }
        projects
    }

    /// Claude sessions belong to their working directory as recorded.
    pub(crate) fn add_claude(&mut self, cwd: Option<&str>, day: &str, tokens: u64) {
        self.add(cwd, day, tokens);
    }

    fn add(&mut self, path: Option<&str>, day: &str, tokens: u64) {
        let (id, name) = match path {
            Some(path) => identify(path, dirs::home_dir().as_deref()),
            None => (String::new(), "Unknown project".to_string()),
        };
        let days = &mut self
            .0
            .entry(id)
            .or_insert_with(|| (name, BTreeMap::new()))
            .1;
        let slot = days.entry(day.to_string()).or_default();
        *slot = slot.saturating_add(tokens);
    }

    pub(crate) fn to_json(&self) -> serde_json::Value {
        let total =
            |days: &BTreeMap<String, u64>| days.values().fold(0u64, |a, b| a.saturating_add(*b));
        let mut rows: Vec<_> = self.0.values().collect();
        rows.sort_by(|a, b| total(&b.1).cmp(&total(&a.1)).then_with(|| a.0.cmp(&b.0)));
        rows.into_iter()
            .map(|(name, days)| {
                serde_json::json!({
                    "name": name,
                    "totalTokens": total(days),
                    "daily": days
                        .iter()
                        .map(|(date, tokens)| serde_json::json!({"date": date, "totalTokens": tokens}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect()
    }
}

/// CodexBar 0.87.0's CodexCanonicalProjectPathResolver for cost rows only.
/// Fall back to the recorded cwd whenever a repository cannot be identified safely.
fn codex_root(cwd: &str, home: Option<&Path>) -> Option<String> {
    let dir = checked_directory(Path::new(cwd), home, 32)?;
    for folder in dir.ancestors().take_while(|path| path.parent().is_some()) {
        let git = folder.join(".git");
        let Ok(meta) = git.symlink_metadata() else {
            continue;
        };
        let root = if meta.is_dir() {
            folder.to_path_buf()
        } else {
            // A linked checkout's pointer is enough. Never open its target or follow a .git link.
            if !meta.is_file() || meta.len() > 65536 {
                return None;
            }
            let mut text = String::new();
            fs::File::open(git)
                .ok()?
                .take(65537)
                .read_to_string(&mut text)
                .ok()?;
            if text.len() > 65536 {
                return None;
            }
            let pointer = text.strip_prefix("gitdir: ")?.trim();
            let target = lexical(&folder.join(pointer.strip_prefix(r"\\?\").unwrap_or(pointer)));
            target
                .ancestors()
                .skip(1)
                .find(|p| p.ends_with(".git/worktrees"))?
                .parent()?
                .parent()?
                .to_path_buf()
        };
        if root.ancestors().any(|p| p.ends_with(".codex/worktrees"))
            || root.starts_with("/private/tmp")
        {
            return None;
        }
        let root = root.to_str()?;
        return Some(if root.starts_with("/private/var/") {
            root["/private".len()..].to_owned()
        } else {
            root.to_owned()
        });
    }
    None
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn checked_directory(path: &Path, home: Option<&Path>, links: u8) -> Option<PathBuf> {
    let raw = path.to_str()?;
    let path = Path::new(raw.strip_prefix(r"\\?\").unwrap_or(raw));
    if links == 0 || !path.is_absolute() || raw.starts_with("//") {
        return None;
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return None;
    }
    let path = lexical(path);
    let lower = path.to_str()?.to_lowercase();
    let candidate = if lower.starts_with("/system/volumes/data/") {
        Path::new(&lower["/system/volumes/data".len()..])
    } else {
        Path::new(&lower)
    };
    if candidate.starts_with("/volumes") {
        return None;
    }
    if let Some(home) = home {
        let home = PathBuf::from(home.to_str()?.to_lowercase());
        if [
            "desktop",
            "documents",
            "downloads",
            "library/mobile documents",
            "library/cloudstorage",
        ]
        .iter()
        .any(|name| candidate.starts_with(home.join(name)))
        {
            return None;
        }
    }
    // Inspect each component without following links into protected folders.
    let mut current = PathBuf::new();
    let mut components = path.components();
    while let Some(part) = components.next() {
        current.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        let meta = current.symlink_metadata().ok()?;
        if meta.is_symlink() {
            let target = current
                .parent()?
                .join(fs::read_link(&current).ok()?)
                .join(components.as_path());
            return checked_directory(&target, home, links - 1);
        }
        if !meta.is_dir() {
            return None;
        }
    }
    Some(current)
}

/// (id, display name) of a project folder. The user folder is "Home", so its
/// name never leaves as a project name; drive letters compare case-insensitively.
fn identify(path: &str, home: Option<&Path>) -> (String, String) {
    let normalize = |path: &str| {
        let mut path = path.replace('\\', "/");
        if path.as_bytes().get(1) == Some(&b':') {
            path[..1].make_ascii_uppercase();
        }
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            path.clone()
        } else {
            trimmed.to_string()
        }
    };
    let id = normalize(path);
    let is_home = home.is_some_and(|home| {
        let home = normalize(&home.to_string_lossy());
        if cfg!(windows) {
            home.eq_ignore_ascii_case(&id)
        } else {
            home == id
        }
    });
    let name = if is_home {
        "Home".to_string()
    } else {
        id.rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&id)
            .to_string()
    };
    (id, name)
}

#[cfg(test)]
mod tests {
    use super::{ProjectDays, identify};

    #[test]
    fn folder_names() {
        let home = std::path::Path::new(r"C:\Users\someone");
        assert_eq!(identify(r"c:\Users\someone", Some(home)).1, "Home");
        assert_eq!(identify("c:/x/repo", None), identify(r"C:\x\repo\", None));
        assert_eq!(identify("/", None).1, "/");
        assert_eq!(identify(r"C:\", None).1, "C:");
    }

    #[test]
    fn codex_projects_sum_to_the_scanned_days_and_keep_sessions_without_cwd() {
        use crate::core::{CostUsageCache, CostUsageFileUsage};
        let dir = tempfile::tempdir().unwrap();
        let mut cache = CostUsageCache::default();
        for (name, tokens) in [("a.jsonl", 30i64), ("b.jsonl", 12)] {
            let path = dir.path().join(name);
            std::fs::write(&path, "{}\n").unwrap();
            let file: CostUsageFileUsage = serde_json::from_value(serde_json::json!({
                "mtime_unix_ms": 0,
                "size": 0,
                "days": {"2026-12-16": {"gpt-5": [tokens, 5, 1]}},
            }))
            .unwrap();
            cache
                .files
                .insert(path.to_string_lossy().into_owned(), file);
        }
        let json = ProjectDays::from_codex_cache(&cache, &Default::default()).to_json();
        assert_eq!(
            json,
            serde_json::json!([{"name": "Unknown project", "totalTokens": 44,
                "daily": [{"date": "2026-12-16", "totalTokens": 44}]}])
        );
    }

    #[test]
    fn codex_matches_mac_daily_projects() {
        // Token fields from CodexBarCLI 0.87.0 cost --provider codex --json
        // on synthetic sessions. Atlas and Orbit are independent, linked, or
        // linked under Desktop where the recorded folder must be retained.
        let reference: serde_json::Value =
            serde_json::from_str(include_str!("cost_projects_mac.json")).unwrap();
        for case in ["independent", "relative", "Desktop"] {
            let home = tempfile::tempdir().unwrap();
            let dir = home.path().join(case);
            let repo = dir.join("Atlas");
            let tree = dir.join("Orbit");
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            std::fs::create_dir_all(repo.join("lib")).unwrap();
            std::fs::create_dir_all(tree.join("src")).unwrap();
            if case == "independent" {
                std::fs::create_dir(tree.join(".git")).unwrap();
            } else {
                // No admin directory is needed or probed.
                std::fs::write(tree.join(".git"), "gitdir: ../Atlas/.git/worktrees/Orbit\n")
                    .unwrap();
            }
            let mut rows = ProjectDays::default();
            let mut claude = ProjectDays::default();
            for (path, date, amount) in [
                (&repo, "2026-12-19", 1000),
                (&tree, "2026-12-20", 600),
                (&tree.join("src"), "2026-12-20", 400),
                (&repo.join("lib"), "2026-12-20", 500),
            ] {
                claude.add_claude(path.to_str(), date, amount);
                let cwd = path.to_str().unwrap();
                let root = super::codex_root(cwd, Some(home.path()));
                rows.add(Some(root.as_deref().unwrap_or(cwd)), date, amount);
            }
            // Claude always groups by the recorded directory, as Codex does on Desktop.
            assert_eq!(claude.to_json(), reference["Desktop"], "{case}");
            assert_eq!(rows.to_json(), reference[case], "{case}");
        }
    }

    #[test]
    fn codex_linked_subfolder_uses_only_a_recognized_git_pointer() {
        let home = tempfile::tempdir().unwrap();
        let tree = home.path().join(".codex/worktrees/id/Orbit");
        let nested = tree.join("src");
        std::fs::create_dir_all(&nested).unwrap();
        let root = || super::codex_root(nested.to_str().unwrap(), Some(home.path()));
        let git = tree.join(".git");
        std::fs::write(&git, "gitdir: ../../../Atlas/.git/worktrees/Orbit\n").unwrap();
        assert_eq!(
            std::path::Path::new(&root().unwrap()).file_name().unwrap(),
            "Atlas"
        );
        std::fs::write(&git, "gitdir: ../../../Atlas/custom\n").unwrap();
        assert_eq!(root(), None);
        std::fs::write(
            &git,
            format!(
                "gitdir: ../../../Atlas/.git/worktrees/Orbit{}",
                " ".repeat(65536)
            ),
        )
        .unwrap();
        assert_eq!(root(), None);
    }
}
