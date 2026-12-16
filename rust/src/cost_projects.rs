//! Tokens per local project and day for `cost --json`. Project names only, never paths.
use std::collections::BTreeMap;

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
            let cwd = crate::codex_workspaces::rollout_session_id(std::path::Path::new(path))
                .and_then(|(_, cwd)| cwd);
            for (day, tokens) in days {
                projects.add_codex(cwd.as_deref(), day, tokens);
            }
        }
        projects
    }

    /// Codex sessions belong to their repository root; a linked worktree to the main one.
    fn add_codex(&mut self, cwd: Option<&str>, day: &str, tokens: u64) {
        let (_, _, root) = crate::codex_workspaces::project_identity(cwd);
        let Some(root) = root else {
            return self.add(None, day, tokens);
        };
        let dot_git = std::path::Path::new(&root).join(".git");
        // Normalized like every other root, so both spellings are one project.
        let path = crate::codex_workspaces::main_worktree_root(&dot_git)
            .and_then(|path| crate::codex_workspaces::project_identity(path.to_str()).2)
            .unwrap_or(root);
        self.add(Some(&path), day, tokens);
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

/// (id, display name) of a project folder. The user folder is "Home", so its
/// name never leaves as a project name; drive letters compare case-insensitively.
fn identify(path: &str, home: Option<&std::path::Path>) -> (String, String) {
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
    fn codex_worktree_counts_as_its_repository_claude_keeps_the_folder_and_no_path_is_emitted() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("myrepo");
        let admin = repo.join(".git").join("worktrees").join("feature");
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::write(admin.join("commondir"), "../..\n").unwrap();
        let tree = dir.path().join("feature-checkout");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", admin.display())).unwrap();
        let other = dir.path().join("other");
        std::fs::create_dir_all(other.join(".git")).unwrap();

        let mut projects = ProjectDays::default();
        projects.add_codex(repo.to_str(), "2026-12-15", 10);
        projects.add_codex(tree.to_str(), "2026-12-16", 5);
        projects.add_codex(other.to_str(), "2026-12-16", 7);
        let mut claude = ProjectDays::default();
        claude.add_claude(tree.to_str(), "2026-12-16", 3);
        assert_eq!(claude.to_json()[0]["name"], "feature-checkout");
        let json = projects.to_json();
        assert_eq!(
            json,
            serde_json::json!([
                {"name": "myrepo", "totalTokens": 15, "daily": [
                    {"date": "2026-12-15", "totalTokens": 10},
                    {"date": "2026-12-16", "totalTokens": 5}]},
                {"name": "other", "totalTokens": 7, "daily": [
                    {"date": "2026-12-16", "totalTokens": 7}]},
            ])
        );
    }
}
