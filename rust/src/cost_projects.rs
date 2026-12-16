//! Tokens per local project and day for `cost --json`. Project names only, never paths.
use std::collections::BTreeMap;

/// Project id -> (display name, day -> tokens).
#[derive(Debug, Default)]
pub struct ProjectDays(BTreeMap<String, (String, BTreeMap<String, u64>)>);

impl ProjectDays {
    /// Codex sessions belong to their repository root; a linked worktree to the main one.
    pub(crate) fn add_codex(&mut self, cwd: &str, day: &str, tokens: u64) {
        let (_, _, root) = crate::codex_workspaces::project_identity(Some(cwd));
        let Some(root) = root else { return };
        let dot_git = std::path::Path::new(&root).join(".git");
        let main = crate::codex_workspaces::main_worktree_root(&dot_git);
        // Normalized like every other root, so both spellings are one project.
        let path = main
            .and_then(|path| crate::codex_workspaces::project_identity(path.to_str()).2)
            .unwrap_or(root);
        self.add(&path, day, tokens);
    }

    /// Claude sessions belong to their working directory as recorded.
    pub(crate) fn add_claude(&mut self, cwd: &str, day: &str, tokens: u64) {
        self.add(&cwd.replace('\\', "/"), day, tokens);
    }

    fn add(&mut self, path: &str, day: &str, tokens: u64) {
        let path = path.trim_end_matches('/');
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let id = path.to_string();
        let days = &mut self
            .0
            .entry(id)
            .or_insert_with(|| (name, BTreeMap::new()))
            .1;
        let slot = days.entry(day.to_string()).or_default();
        *slot = slot.saturating_add(tokens);
    }

    pub(crate) fn to_json(&self) -> serde_json::Value {
        self.0
            .values()
            .map(|(name, days)| {
                serde_json::json!({
                    "name": name,
                    "totalTokens": days.values().fold(0u64, |a, b| a.saturating_add(*b)),
                    "daily": days
                        .iter()
                        .map(|(date, tokens)| serde_json::json!({"date": date, "totalTokens": tokens}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::ProjectDays;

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
        projects.add_codex(repo.to_str().unwrap(), "2026-12-15", 10);
        projects.add_codex(tree.to_str().unwrap(), "2026-12-16", 5);
        projects.add_codex(other.to_str().unwrap(), "2026-12-16", 7);
        let mut claude = ProjectDays::default();
        claude.add_claude(tree.to_str().unwrap(), "2026-12-16", 3);
        assert_eq!(claude.to_json()[0]["name"], "feature-checkout");
        let json = projects.to_json();
        let mut rows: Vec<_> = json.as_array().unwrap().clone();
        rows.sort_by_key(|p| p["name"].as_str().unwrap().to_string());
        assert_eq!(
            serde_json::Value::Array(rows),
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
