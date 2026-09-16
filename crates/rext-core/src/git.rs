use crate::buffer::Buffer;
use crate::diff::{BufferDiff, DiffHunk, compute_diff};
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum StatusCode {
    Modified,
    TypeChanged,
    Added,
    Deleted,
    Renamed,
    Copied,
    #[default]
    Unmodified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct TrackedStatus {
    pub index_status: StatusCode,
    pub worktree_status: StatusCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum UnmergedCode {
    Added,
    Deleted,
    #[default]
    Updated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum FileStatus {
    #[default]
    Untracked,
    Ignored,
    Unmerged(UnmergedCode, UnmergedCode),
    Tracked(TrackedStatus),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageStatus {
    Staged,
    Unstaged,
    PartiallyStaged,
}

impl Default for StageStatus {
    fn default() -> Self {
        StageStatus::Unstaged
    }
}

impl StageStatus {
    pub fn has_staged(self) -> bool {
        matches!(self, StageStatus::Staged | StageStatus::PartiallyStaged)
    }

    pub fn has_unstaged(self) -> bool {
        matches!(self, StageStatus::Unstaged | StageStatus::PartiallyStaged)
    }

    pub fn as_bool(self) -> Option<bool> {
        match self {
            StageStatus::Staged => Some(true),
            StageStatus::Unstaged => Some(false),
            StageStatus::PartiallyStaged => None,
        }
    }
}

impl FileStatus {
    pub fn staging(self) -> StageStatus {
        match self {
            FileStatus::Untracked | FileStatus::Ignored | FileStatus::Unmerged(..) => {
                StageStatus::Unstaged
            }
            FileStatus::Tracked(t) => match (t.index_status, t.worktree_status) {
                (StatusCode::Unmodified, _) => StageStatus::Unstaged,
                (_, StatusCode::Unmodified) => StageStatus::Staged,
                _ => StageStatus::PartiallyStaged,
            },
        }
    }

    pub fn is_created(self) -> bool {
        match self {
            FileStatus::Tracked(t) => {
                matches!(t.index_status, StatusCode::Added)
                    || matches!(t.worktree_status, StatusCode::Added)
            }
            FileStatus::Untracked => true,
            _ => false,
        }
    }

    pub fn is_modified(self) -> bool {
        match self {
            FileStatus::Tracked(t) => {
                matches!(t.index_status, StatusCode::Modified)
                    || matches!(t.worktree_status, StatusCode::Modified)
            }
            _ => false,
        }
    }

    pub fn is_deleted(self) -> bool {
        match self {
            FileStatus::Tracked(t) => {
                t.index_status == StatusCode::Deleted || t.worktree_status == StatusCode::Deleted
            }
            _ => false,
        }
    }

    pub fn is_conflicted(self) -> bool {
        matches!(self, FileStatus::Unmerged(..))
    }

    pub fn is_untracked(self) -> bool {
        matches!(self, FileStatus::Untracked)
    }
}

#[derive(Clone, Debug, Default)]
pub struct GitEntry {
    pub path: PathBuf,
    pub status: FileStatus,
    pub staging: StageStatus,
    pub staged_add: usize,
    pub staged_del: usize,
    pub unstaged_add: usize,
    pub unstaged_del: usize,
}

#[derive(Clone, Debug)]
pub struct StashEntry {
    pub index: usize,
    pub message: String,
    pub id: String,
}

#[derive(Clone, Debug, Default)]
pub struct HeadInfo {
    pub branch: Option<String>,
    pub short_sha: Option<String>,
    pub message: Option<String>,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

/// One history row for the Git History tab.
#[derive(Clone, Debug)]
pub struct CommitEntry {
    pub sha: String,
    pub short_sha: String,
    pub message: String,
    pub subject: String,
    pub author: String,
    pub time: i64,
}

/// Old/new texts of one file inside a commit (first-parent base).
#[derive(Clone, Debug)]
pub struct CommitFile {
    pub path: PathBuf,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
}

/// Recent commits, newest first.
pub fn log(root: &Path, limit: usize) -> Vec<CommitEntry> {
    let mut out = Vec::new();
    let Ok(repo) = git2::Repository::open(root) else {
        return out;
    };
    let Ok(mut walk) = repo.revwalk() else {
        return out;
    };
    let _ = walk.set_sorting(git2::Sort::TIME);
    if walk.push_head().is_err() {
        return out;
    }
    for oid in walk.take(limit.max(1)) {
        let Ok(oid) = oid else { continue };
        let Ok(commit) = repo.find_commit(oid) else { continue };
        let message = commit.message().unwrap_or("").to_string();
        let subject = message.lines().next().unwrap_or("").to_string();
        let author = commit.author().name().unwrap_or("").to_string();
        let sha = oid.to_string();
        out.push(CommitEntry {
            short_sha: sha.chars().take(7).collect(),
            sha,
            message,
            subject,
            author,
            time: commit.time().seconds(),
        });
    }
    out
}

/// Blob text at a commit (or first parent) for changeview tabs.
pub fn blob_at(root: &Path, sha: &str, rel: &Path, parent: bool) -> Option<String> {
    let repo = git2::Repository::open(root).ok()?;
    let oid = git2::Oid::from_str(sha).ok()?;
    let commit = repo.find_commit(oid).ok()?;
    let tree = if parent {
        commit.parent_id(0).ok().and_then(|p| repo.find_commit(p).ok())?.tree().ok()?
    } else {
        commit.tree().ok()?
    };
    let entry = tree.get_path(rel).ok()?;
    let blob = entry.to_object(&repo).ok()?.peel_to_blob().ok()?;
    String::from_utf8(blob.content().to_vec()).ok()
}

/// Stash file texts: stash commit vs its base (first parent).
pub fn stash_files(root: &Path, index: usize) -> Vec<CommitFile> {
    let mut out = Vec::new();
    let Ok(mut repo) = git2::Repository::open(root) else {
        return out;
    };
    let mut target: Option<git2::Oid> = None;
    let _ = repo.stash_foreach(|i, _, id| {
        if i == index {
            target = Some(*id);
        }
        true
    });
    let Some(oid) = target else {
        return out;
    };
    let Ok(commit) = repo.find_commit(oid) else {
        return out;
    };
    // Stash commits: first parent = HEAD base, trees hold worktree state.
    let base_tree = commit.parent_id(0).ok().and_then(|p| repo.find_commit(p).ok()).and_then(|c| c.tree().ok());
    let work_tree = commit.tree().ok();
    let mut paths: Vec<PathBuf> = Vec::new();
    for t in [&base_tree, &work_tree].into_iter().flatten() {
        let mut stack: Vec<(git2::Tree, PathBuf)> = vec![(t.clone(), PathBuf::new())];
        while let Some((tree, prefix)) = stack.pop() {
            for entry in tree.iter() {
                let Some(name) = entry.name() else { continue };
                let p = prefix.join(name);
                match entry.kind() {
                    Some(git2::ObjectType::Blob) => paths.push(p),
                    Some(git2::ObjectType::Tree) => {
                        if let Ok(obj) = entry.to_object(&repo)
                            && let Ok(st) = obj.peel_to_tree() {
                                stack.push((st, p));
                            }
                    }
                    _ => {}
                }
            }
        }
    }
    paths.sort();
    paths.dedup();
    let blob_text = |tree: Option<&git2::Tree>, path: &Path| -> Option<String> {
        let t = tree?;
        let entry = t.get_path(path).ok()?;
        let blob = entry.to_object(&repo).ok()?.peel_to_blob().ok()?;
        String::from_utf8(blob.content().to_vec()).ok()
    };
    for p in paths {
        let old_text = blob_text(base_tree.as_ref(), &p);
        let new_text = blob_text(work_tree.as_ref(), &p);
        if old_text != new_text {
            out.push(CommitFile { path: p, old_text, new_text });
        }
    }
    out
}

/// Per-file old/new texts for a commit. Old = first-parent version,
/// new = commit version; None = absent on that side (added/deleted).
pub fn commit_files(root: &Path, sha: &str) -> Vec<CommitFile> {
    let mut out = Vec::new();
    let Ok(repo) = git2::Repository::open(root) else {
        return out;
    };
    let Ok(oid) = git2::Oid::from_str(sha) else {
        return out;
    };
    let Ok(commit) = repo.find_commit(oid) else {
        return out;
    };
    let Ok(new_tree) = commit.tree() else {
        return out;
    };
    let old_tree = commit.parent_id(0).ok().and_then(|p| repo.find_commit(p).ok()).and_then(|c| c.tree().ok());
    let mut paths: Vec<PathBuf> = Vec::new();
    // Full recursive walk (collects nested paths).
    fn walk_tree(repo: &git2::Repository, tree: &git2::Tree, prefix: &Path, out: &mut Vec<PathBuf>) {
        for entry in tree.iter() {
            let Some(name) = entry.name() else { continue };
            let p = prefix.join(name);
            match entry.kind() {
                Some(git2::ObjectType::Blob) => out.push(p),
                Some(git2::ObjectType::Tree) => {
                    if let Ok(obj) = entry.to_object(repo)
                        && let Ok(t) = obj.peel_to_tree() {
                            walk_tree(repo, &t, &p, out);
                        }
                }
                _ => {}
            }
        }
    }
    let mut new_paths = Vec::new();
    walk_tree(&repo, &new_tree, Path::new(""), &mut new_paths);
    let mut old_paths = Vec::new();
    if let Some(ref t) = old_tree {
        walk_tree(&repo, t, Path::new(""), &mut old_paths);
    }
    paths.extend(new_paths.iter().cloned());
    paths.extend(old_paths.iter().filter(|p| !new_paths.contains(p)).cloned());
    paths.sort();
    paths.dedup();
    let blob_text = |tree: Option<&git2::Tree>, path: &Path| -> Option<String> {
        let t = tree?;
        let entry = t.get_path(path).ok()?;
        let blob = entry.to_object(&repo).ok()?.peel_to_blob().ok()?;
        String::from_utf8(blob.content().to_vec()).ok()
    };
    for p in paths {
        let old_text = blob_text(old_tree.as_ref(), &p);
        let new_text = blob_text(Some(&new_tree), &p);
        if old_text != new_text {
            out.push(CommitFile { path: p, old_text, new_text });
        }
    }
    out
}

fn idx_code(s: git2::Status) -> StatusCode {
    if s.contains(git2::Status::INDEX_NEW) {
        StatusCode::Added
    } else if s.contains(git2::Status::INDEX_MODIFIED) {
        StatusCode::Modified
    } else if s.contains(git2::Status::INDEX_DELETED) {
        StatusCode::Deleted
    } else if s.contains(git2::Status::INDEX_RENAMED) {
        StatusCode::Renamed
    } else if s.contains(git2::Status::INDEX_TYPECHANGE) {
        StatusCode::TypeChanged
    } else {
        StatusCode::Unmodified
    }
}

fn wt_code(s: git2::Status) -> StatusCode {
    if s.contains(git2::Status::WT_NEW) {
        StatusCode::Added
    } else if s.contains(git2::Status::WT_MODIFIED) {
        StatusCode::Modified
    } else if s.contains(git2::Status::WT_DELETED) {
        StatusCode::Deleted
    } else if s.contains(git2::Status::WT_RENAMED) {
        StatusCode::Renamed
    } else if s.contains(git2::Status::WT_TYPECHANGE) {
        StatusCode::TypeChanged
    } else {
        StatusCode::Unmodified
    }
}

fn map_status(s: git2::Status) -> FileStatus {
    if s.contains(git2::Status::CONFLICTED) {
        return FileStatus::Unmerged(UnmergedCode::Updated, UnmergedCode::Updated);
    }
    if s.contains(git2::Status::IGNORED) {
        return FileStatus::Ignored;
    }
    let index_bits = s.intersects(
        git2::Status::INDEX_NEW
            | git2::Status::INDEX_MODIFIED
            | git2::Status::INDEX_DELETED
            | git2::Status::INDEX_RENAMED
            | git2::Status::INDEX_TYPECHANGE,
    );
    if s.contains(git2::Status::WT_NEW) && !index_bits {
        return FileStatus::Untracked;
    }
    FileStatus::Tracked(TrackedStatus {
        index_status: idx_code(s),
        worktree_status: wt_code(s),
    })
}

pub fn open_repo(root: &Path) -> Option<git2::Repository> {
    git2::Repository::open(root).ok()
}

fn numstat(diff: &git2::Diff) -> HashMap<PathBuf, (usize, usize)> {
    let mut out = HashMap::new();
    let n = diff.stats().map(|s| s.files_changed()).unwrap_or(0);
    for i in 0..n {
        let Ok(Some(patch)) = git2::Patch::from_diff(diff, i) else {
            continue;
        };
        let Some(delta) = diff.get_delta(i) else { continue };
        let path = delta.old_file().path().or_else(|| delta.new_file().path());
        let (ctx, added, removed) = patch.line_stats().unwrap_or((0, 0, 0));
        let _ = ctx;
        if let Some(p) = path {
            out.insert(p.to_path_buf(), (added, removed));
        }
    }
    out
}

/// Full status scan: entries + per-side diff stats + stash list + HEAD info.
pub fn scan(
    repo: &mut git2::Repository,
    root: &Path,
) -> (Vec<GitEntry>, Vec<StashEntry>, HeadInfo) {    let mut entries = Vec::new();
    let mut opts = git2::StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(false)
        .include_ignored(false)
        .renames_head_to_index(true);
    if let Ok(statuses) = repo.statuses(Some(&mut opts)) {
        for e in statuses.iter() {
            let Some(p) = e.path() else { continue };
            if p.ends_with('/') {
                continue;
            }
            let status = map_status(e.status());
            entries.push(GitEntry {
                path: PathBuf::from(p),
                status,
                staging: status.staging(),
                ..Default::default()
            });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    // Per-side stats: HEAD->index (staged) and index->workdir (unstaged).
    if let Ok(head_tree) = repo.head().and_then(|h| h.peel_to_commit()).and_then(|c| c.tree()) {
        if let Ok(index) = repo.index() {
            if let (Ok(ti), Ok(iw)) = (
                repo.diff_tree_to_index(Some(&head_tree), Some(&index), None),
                repo.diff_index_to_workdir(Some(&index), None),
            ) {
                let staged = numstat(&ti);
                let unstaged = numstat(&iw);
                for e in &mut entries {
                    if let Some((a, d)) = staged.get(&e.path) {
                        e.staged_add = *a;
                        e.staged_del = *d;
                    }
                    if let Some((a, d)) = unstaged.get(&e.path) {
                        e.unstaged_add = *a;
                        e.unstaged_del = *d;
                    }
                }
            }
        }
    }
    // Untracked files: whole file counts as added.
    for e in &mut entries {
        if e.status.is_untracked()
            && let Ok(text) = std::fs::read_to_string(root.join(&e.path))
        {
            let n = text.lines().count();
            e.unstaged_add = n;
        }
    }

    let mut stash = Vec::new();
    let _ = repo.stash_foreach(|index, message, id| {
        stash.push(StashEntry {
            index,
            message: message.to_string(),
            id: id.to_string(),
        });
        true
    });

    (entries, stash, head_info(repo))
}

pub fn head_info(repo: &git2::Repository) -> HeadInfo {
    let mut info = HeadInfo::default();
    if let Ok(head) = repo.head() {
        if head.is_branch()
            && let Some(name) = head.shorthand().map(|s| s.to_string())
        {
            info.branch = Some(name.clone());
            if let Ok(branch) = repo.find_branch(&name, git2::BranchType::Local)
                && let Ok(up) = branch.upstream()
            {
                info.upstream = up.name().ok().flatten().map(|s| s.to_string());
                if let (Some(l), Some(u)) = (head.target(), up.get().target())
                    && let Ok((a, b)) = repo.graph_ahead_behind(l, u)
                {
                    info.ahead = a;
                    info.behind = b;
                }
            }
        }
        if let Ok(commit) = head.peel_to_commit() {
            info.short_sha = Some(commit.id().to_string()[..7].to_string());
            info.message = commit.summary().map(|s| s.to_string());
        }
    }
    info
}

pub fn head_message(repo: &git2::Repository) -> Option<String> {
    repo.head()
        .ok()?
        .peel_to_commit()
        .ok()?
        .message()
        .map(|s| s.to_string())
}

fn for_each_rel(root: &Path, rels: &[PathBuf], mut f: impl FnMut(&Path)) {
    for r in rels {
        f(&root.join(r));
    }
}

pub fn stage_paths(root: &Path, rels: &[PathBuf]) -> anyhow::Result<()> {
    let repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    let mut index = repo.index()?;
    for_each_rel(root, rels, |abs| {
        let Ok(rel) = abs.strip_prefix(root) else { return };
        if abs.exists() {
            let _ = index.add_path(rel);
        } else {
            let _ = index.remove_path(rel);
        }
    });
    index.write()?;
    Ok(())
}

pub fn unstage_paths(root: &Path, rels: &[PathBuf]) -> anyhow::Result<()> {
    let repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    if let Ok(head) = repo.head().and_then(|h| h.peel_to_commit()) {
        let mut specs: Vec<&Path> = Vec::new();
        for r in rels {
            specs.push(r.as_path());
        }
        repo.reset_default(Some(head.as_object()), specs)?;
    } else {
        let mut index = repo.index()?;
        for_each_rel(root, rels, |abs| {
            if let Ok(rel) = abs.strip_prefix(root) {
                let _ = index.remove_path(rel);
            }
        });
        index.write()?;
    }
    Ok(())
}

pub fn commit(root: &Path, message: &str, amend: bool, signoff: bool) -> anyhow::Result<()> {
    let repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    let sig = repo.signature()?;
    let mut msg = message.trim().to_string();
    if signoff
        && let (Some(name), Some(email)) = (sig.name(), sig.email())
    {
        msg.push_str(&format!("\n\nSigned-off-by: {name} <{email}>"));
    }
    let mut index = repo.index()?;
    let tree_id = index.write_tree()?;
    let tree = repo.find_tree(tree_id)?;
    if amend {
        let head = repo.head()?.peel_to_commit()?;
        head.amend(
            Some("HEAD"),
            Some(&sig),
            Some(&sig),
            None,
            Some(&msg),
            Some(&tree),
        )?;
        return Ok(());
    }
    let parents: Vec<git2::Commit> = repo
        .head()
        .and_then(|h| h.peel_to_commit())
        .map(|c| vec![c])
        .unwrap_or_default();
    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, &msg, &tree, &parent_refs)?;
    Ok(())
}

/// Lathe `perform_checkout`: reset index + worktree for tracked paths.
pub fn discard_tracked(root: &Path, rels: &[PathBuf]) -> anyhow::Result<()> {
    let repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    let head = repo.head()?.peel_to_commit()?;
    let specs: Vec<&Path> = rels.iter().map(|r| r.as_path()).collect();
    repo.reset_default(Some(head.as_object()), &specs)?;
    let tree = head.tree()?;
    let mut cb = git2::build::CheckoutBuilder::new();
    cb.force().remove_untracked(false);
    for s in &specs {
        cb.path(s);
    }
    repo.checkout_tree(head.tree()?.as_object(), Some(&mut cb))?;
    let _ = tree;
    Ok(())
}

pub fn trash_untracked(root: &Path, rels: &[PathBuf]) -> anyhow::Result<()> {
    for r in rels {
        let abs = root.join(r);
        if abs.is_dir() {
            std::fs::remove_dir_all(&abs)?;
        } else {
            std::fs::remove_file(&abs)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StashKind {
    All,
    Tracked,
    Staged,
}

pub fn stash_push(root: &Path, kind: StashKind, message: Option<&str>) -> anyhow::Result<()> {
    if kind == StashKind::Staged {
        // No libgit2 flag maps to `git stash push --staged`.
        let mut cmd = std::process::Command::new("git");
        cmd.current_dir(root).arg("stash").arg("push").arg("--staged");
        if let Some(m) = message {
            cmd.arg("-m").arg(m);
        }
        let out = cmd.output()?;
        anyhow::ensure!(out.status.success(), "stash failed");
        return Ok(());
    }
    let mut repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    let sig = repo.signature()?;
    let flags = match kind {
        StashKind::All => git2::StashFlags::INCLUDE_UNTRACKED,
        _ => git2::StashFlags::DEFAULT,
    };
    repo.stash_save(&sig, message.unwrap_or("rext stash"), Some(flags))?;
    Ok(())
}

pub fn stash_pop(root: &Path, index: usize) -> anyhow::Result<()> {
    let mut repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    repo.stash_pop(index, None)?;
    Ok(())
}

pub fn stash_apply(root: &Path, index: usize) -> anyhow::Result<()> {
    let mut repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    repo.stash_apply(index, None)?;
    Ok(())
}

pub fn stash_drop(root: &Path, index: usize) -> anyhow::Result<()> {
    let mut repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    repo.stash_drop(index)?;
    Ok(())
}

fn run_git(root: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
}

pub fn push(root: &Path) -> anyhow::Result<String> {
    run_git(root, &["push"])
}

pub fn push_upstream(root: &Path, branch: &str) -> anyhow::Result<String> {
    run_git(root, &["push", "--set-upstream", "origin", branch])
}

pub fn force_push(root: &Path) -> anyhow::Result<String> {
    run_git(root, &["push", "--force-with-lease"])
}

pub fn pull(root: &Path) -> anyhow::Result<String> {
    run_git(root, &["pull"])
}

pub fn fetch(root: &Path) -> anyhow::Result<String> {
    run_git(root, &["fetch"])
}

/// HEAD / index / worktree texts for one file (rel path).
pub struct FileTexts {
    pub base: String,
    pub index: String,
    pub work: String,
    pub in_index: bool,
}

pub fn file_texts(root: &Path, rel: &Path) -> Option<FileTexts> {
    let repo = open_repo(root)?;
    let base = head_blob(&repo, root, &root.join(rel)).unwrap_or_default();
    let (index, in_index) = match repo.index().ok()?.get_path(rel, 0) {
        Some(e) => (
            repo.find_blob(e.id)
                .ok()
                .and_then(|b| String::from_utf8(b.content().to_vec()).ok())
                .unwrap_or_default(),
            true,
        ),
        None => (String::new(), false),
    };
    let work = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
    Some(FileTexts {
        base,
        index,
        work,
        in_index,
    })
}

fn head_blob(repo: &git2::Repository, root: &Path, abs: &Path) -> Option<String> {
    crate::diff::git_head_version(repo, root, abs)
}

/// Per-hunk view for the panel: work hunks + staged flags from the
/// HEAD-vs-index projection.
pub struct HunkView {
    pub hunks: BufferDiff,
    pub base_lines: Vec<String>,
    pub work_lines: Vec<String>,
    pub staged: Vec<bool>,
}

pub fn hunk_view(root: &Path, rel: &Path) -> Option<HunkView> {
    let t = file_texts(root, rel)?;
    let work_buf = Buffer::from_str(&t.work);
    let hunks = compute_diff(&t.base, &work_buf);
    let base_lines: Vec<String> = t.base.lines().map(|s| s.to_string()).collect();
    let work_lines: Vec<String> = t.work.lines().map(|s| s.to_string()).collect();
    let index_lines: Vec<String> = t.index.lines().map(|s| s.to_string()).collect();
    // Map each work-hunk base range through the base-vs-index diff to
    // the index range, then compare with work lines.
    let index_buf = Buffer::from_str(&t.index);
    let idx_diff = compute_diff(&t.base, &index_buf);
    let staged = hunks
        .hunks
        .iter()
        .map(|h| hunk_matches_index(h, &idx_diff, &index_lines, &work_lines))
        .collect();
    Some(HunkView {
        hunks,
        base_lines,
        work_lines,
        staged,
    })
}

/// True when the index already contains the worktree hunk content.
fn hunk_matches_index(
    h: &DiffHunk,
    idx_diff: &BufferDiff,
    index_lines: &[String],
    work_lines: &[String],
) -> bool {
    // No staged edits at all touching the hunk's base range: the hunk is
    // staged iff the worktree lines already equal HEAD lines there... no:
    // unstaged iff work differs from index at the projected range.
    let mut shift: isize = 0;
    for ih in &idx_diff.hunks {
        if ih.base_rows.end <= h.base_rows.start {
            shift += ih.buffer_rows.len() as isize - ih.base_rows.len() as isize;
        }
    }
    let start = (h.base_rows.start as isize + shift).max(0) as usize;
    let end = (start as isize + h.buffer_rows.len() as isize).max(start as isize) as usize;
    let got = index_lines.get(start..end.min(index_lines.len()));
    let want = work_lines.get(h.buffer_rows.clone());
    matches!((got, want), (Some(g), Some(w)) if g == w)
}

fn patch_for_hunk(
    rel: &Path,
    old_lines: &[String],
    new_lines: &[String],
    old_range: Range<usize>,
    new_range: Range<usize>,
    new_file: bool,
    deleted_file: bool,
) -> String {
    const CTX: usize = 3;
    let old_start = old_range.start.saturating_sub(CTX);
    let old_end = (old_range.end + CTX).min(old_lines.len());
    let (new_start, new_end) = if new_file || deleted_file {
        (old_start, old_end)
    } else {
        (
            new_range.start.saturating_sub(CTX),
            (new_range.end + CTX).min(new_lines.len()),
        )
    };
    let rel = rel.display().to_string();
    let old_name = if new_file { "/dev/null".to_string() } else { format!("a/{rel}") };
    let new_name = if deleted_file { "/dev/null".to_string() } else { format!("b/{rel}") };
    let mut out = String::new();
    out.push_str(&format!("diff --git {old_name} {new_name}\n"));
    out.push_str(&format!("--- {old_name}\n"));
    out.push_str(&format!("+++ {new_name}\n"));
    let old_count = old_end - old_start;
    let new_count = new_end - new_start;
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        old_start + 1,
        old_count,
        new_start + 1,
        new_count
    ));
    if new_file {
        for l in &new_lines[new_start..new_end] {
            out.push('+');
            out.push_str(l);
            out.push('\n');
        }
        return out;
    }
    if deleted_file {
        for l in &old_lines[old_start..old_end] {
            out.push('-');
            out.push_str(l);
            out.push('\n');
        }
        return out;
    }
    // Merge context + changed lines across the window.
    let mut oi = old_start;
    let mut ni = new_start;
    let changed_old = old_range.clone();
    let changed_new = new_range.clone();
    while oi < old_end || ni < new_end {
        let in_old = changed_old.contains(&oi) && oi < old_end;
        let in_new = changed_new.contains(&ni) && ni < new_end;
        if in_old && in_new {
            out.push('-');
            out.push_str(&old_lines[oi]);
            out.push('\n');
            out.push('+');
            out.push_str(&new_lines[ni]);
            out.push('\n');
            oi += 1;
            ni += 1;
        } else if in_old || (oi < old_end && ni >= new_end) {
            out.push('-');
            out.push_str(&old_lines[oi]);
            out.push('\n');
            oi += 1;
        } else if in_new || (ni < new_end && oi >= old_end) {
            out.push('+');
            out.push_str(&new_lines[ni]);
            out.push('\n');
            ni += 1;
        } else {
            out.push(' ');
            out.push_str(&old_lines[oi]);
            out.push('\n');
            oi += 1;
            ni += 1;
        }
    }
    out
}

/// Stage (`stage=true`) or unstage one worktree hunk via `git apply`
/// against the index. `h` comes from `compute_diff(base, work)`.
pub fn apply_hunk(root: &Path, rel: &Path, h: &DiffHunk, stage: bool) -> anyhow::Result<()> {
    let repo = open_repo(root).ok_or_else(|| anyhow::anyhow!("not a git repo"))?;
    let t = file_texts(root, rel).ok_or_else(|| anyhow::anyhow!("cannot read file"))?;
    let base_lines: Vec<String> = t.base.lines().map(|s| s.to_string()).collect();
    let work_lines: Vec<String> = t.work.lines().map(|s| s.to_string()).collect();
    let index_lines: Vec<String> = t.index.lines().map(|s| s.to_string()).collect();
    let new_file = base_lines.is_empty() && !t.in_index;
    let patch = if stage {
        patch_for_hunk(
            rel,
            &base_lines,
            &work_lines,
            h.base_rows.clone(),
            h.buffer_rows.clone(),
            new_file,
            false,
        )
    } else {
        // Unstage: revert the index hunk region to HEAD lines. Map the
        // work hunk's base range through the base-vs-index diff.
        let index_buf = Buffer::from_str(&t.index);
        let idx_diff = compute_diff(&t.base, &index_buf);
        let mut shift: isize = 0;
        for ih in &idx_diff.hunks {
            if ih.base_rows.end <= h.base_rows.start {
                shift += ih.buffer_rows.len() as isize - ih.base_rows.len() as isize;
            }
        }
        let start = (h.base_rows.start as isize + shift).max(0) as usize;
        let len = h.base_rows.len();
        let idx_range = start..(start + len).min(index_lines.len().saturating_add(len));
        let deleted_file = t.work.is_empty() && work_lines.is_empty();
        patch_for_hunk(
            rel,
            &index_lines,
            &base_lines,
            idx_range,
            h.base_rows.clone(),
            false,
            deleted_file,
        )
    };
    let diff = git2::Diff::from_buffer(patch.as_bytes())?;
    repo.apply(&diff, git2::ApplyLocation::Index, None)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_repo(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rext-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        run_git(&dir, &["init"]).unwrap();
        run_git(&dir, &["config", "user.email", "t@t"]).unwrap();
        run_git(&dir, &["config", "user.name", "t"]).unwrap();
        dir
    }

    fn commit_all(dir: &Path, msg: &str) {
        run_git(dir, &["add", "."]).unwrap();
        run_git(dir, &["commit", "-m", msg]).unwrap();
    }

    #[test]
    fn status_mapping() {
        let dir = test_repo("status");
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        commit_all(&dir, "init");
        std::fs::write(dir.join("a.txt"), "one\nTWO\n").unwrap();
        std::fs::write(dir.join("b.txt"), "new\n").unwrap();
        let mut repo = open_repo(&dir).unwrap();
        let (entries, _, _) = scan(&mut repo, &dir);
        let a = entries.iter().find(|e| e.path == PathBuf::from("a.txt")).unwrap();
        assert_eq!(a.staging, StageStatus::Unstaged);
        assert!(a.status.is_modified());
        let b = entries.iter().find(|e| e.path == PathBuf::from("b.txt")).unwrap();
        assert_eq!(b.status, FileStatus::Untracked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_unstage_file() {
        let dir = test_repo("stagefile");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit_all(&dir, "init");
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        stage_paths(&dir, &[PathBuf::from("a.txt")]).unwrap();
        let mut repo = open_repo(&dir).unwrap();
        let (entries, _, _) = scan(&mut repo, &dir);
        let a = entries.iter().find(|e| e.path == PathBuf::from("a.txt")).unwrap();
        assert_eq!(a.staging, StageStatus::Staged);
        unstage_paths(&dir, &[PathBuf::from("a.txt")]).unwrap();
        let (entries, _, _) = scan(&mut repo, &dir);
        let a = entries.iter().find(|e| e.path == PathBuf::from("a.txt")).unwrap();
        assert_eq!(a.staging, StageStatus::Unstaged);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_unstage_hunk() {
        let dir = test_repo("stagehunk");
        std::fs::write(dir.join("a.txt"), "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\n").unwrap();
        commit_all(&dir, "init");
        std::fs::write(dir.join("a.txt"), "l1\nL2\nl3\nl4\nl5\nl6\nl7\nL8\n").unwrap();
        let rel = PathBuf::from("a.txt");
        let view = hunk_view(&dir, &rel).unwrap();
        assert_eq!(view.hunks.hunks.len(), 2);
        assert_eq!(view.staged, vec![false, false]);
        apply_hunk(&dir, &rel, &view.hunks.hunks[0], true).unwrap();
        let view = hunk_view(&dir, &rel).unwrap();
        assert_eq!(view.staged, vec![true, false]);
        apply_hunk(&dir, &rel, &view.hunks.hunks[0], false).unwrap();
        let view = hunk_view(&dir, &rel).unwrap();
        assert_eq!(view.staged, vec![false, false]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_and_stash() {
        let dir = test_repo("commitstash");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit_all(&dir, "init");
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        stage_paths(&dir, &[PathBuf::from("a.txt")]).unwrap();
        commit(&dir, "second", false, false).unwrap();
        let mut repo = open_repo(&dir).unwrap();
        let (entries, _, head) = scan(&mut repo, &dir);
        assert!(entries.is_empty());
        assert_eq!(head.message.as_deref(), Some("second"));
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        stash_push(&dir, StashKind::Tracked, Some("wip")).unwrap();
        let (entries, stash, _) = scan(&mut repo, &dir);
        assert!(entries.is_empty());
        assert_eq!(stash.len(), 1);
        stash_pop(&dir, 0).unwrap();
        let (entries, stash, _) = scan(&mut repo, &dir);
        assert_eq!(entries.len(), 1);
        assert!(stash.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discard_tracked_file() {
        let dir = test_repo("discard");
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        commit_all(&dir, "init");
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        discard_tracked(&dir, &[PathBuf::from("a.txt")]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
