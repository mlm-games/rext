use crate::buffer::{Buffer, BufferId};
use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHunk {
    pub buffer_rows: Range<usize>,
    pub base_rows: Range<usize>,
    pub kind: HunkKind,
}

#[derive(Clone, Debug, Default)]
pub struct BufferDiff {
    pub hunks: Vec<DiffHunk>,
    pub buffer_version: u64,
}

impl BufferDiff {
    pub fn is_empty(&self) -> bool {
        self.hunks.is_empty()
    }

    pub fn hunks_intersecting_rows(
        &self,
        rows: Range<usize>,
    ) -> impl Iterator<Item = &DiffHunk> {
        self.hunks.iter().filter(move |h| {
            h.buffer_rows.start < rows.end && h.buffer_rows.end > rows.start
        })
    }

    pub fn changed_row_counts(&self) -> (usize, usize) {
        let mut added = 0;
        let mut removed = 0;
        for h in &self.hunks {
            match h.kind {
                HunkKind::Added => added += h.buffer_rows.len(),
                HunkKind::Modified => {
                    added += h.buffer_rows.len();
                    removed += h.base_rows.len();
                }
                HunkKind::Deleted => removed += h.base_rows.len(),
            }
        }
        (added, removed)
    }
}

pub fn compute_diff(base_text: &str, buffer: &Buffer) -> BufferDiff {
    use imara_diff::{Algorithm, Diff, InternedInput, sources::lines};

    let buffer_text = (0..buffer.len_lines())
        .map(|r| buffer.line(r))
        .collect::<Vec<_>>()
        .join("\n");
    let buffer_text_nl = if buffer_text.ends_with('\n') || buffer_text.is_empty() {
        buffer_text.clone()
    } else {
        format!("{buffer_text}\n")
    };
    let base_nl = if base_text.ends_with('\n') || base_text.is_empty() {
        base_text.to_string()
    } else {
        format!("{base_text}\n")
    };

    if base_nl == buffer_text_nl {
        return BufferDiff {
            hunks: Vec::new(),
            buffer_version: buffer.version(),
        };
    }

    let input = InternedInput::new(lines(base_nl.as_str()), lines(buffer_text_nl.as_str()));
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);

    let mut hunks = Vec::new();
    for hunk in diff.hunks() {
        let before = hunk.before.start as usize..hunk.before.end as usize;
        let after = hunk.after.start as usize..hunk.after.end as usize;
        let kind = if before.is_empty() {
            HunkKind::Added
        } else if after.is_empty() {
            HunkKind::Deleted
        } else {
            HunkKind::Modified
        };
        // Deleted hunks anchor to the buffer row where the deletion happened.
        let buffer_rows = if kind == HunkKind::Deleted {
            after.start..after.start
        } else {
            after.clone()
        };
        hunks.push(DiffHunk {
            buffer_rows,
            base_rows: before,
            kind,
        });
    }

    BufferDiff {
        hunks,
        buffer_version: buffer.version(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct DiffStore {
    by_buffer: HashMap<BufferId, BufferDiff>,
    base_texts: HashMap<BufferId, String>,
}

impl DiffStore {
    pub fn update(&mut self, id: BufferId, base_text: Option<String>, buffer: &Buffer) {
        match base_text {
            None => {
                self.by_buffer.remove(&id);
                self.base_texts.remove(&id);
            }
            Some(base) => {
                let changed_base = self.base_texts.get(&id) != Some(&base);
                let stale = self
                    .by_buffer
                    .get(&id)
                    .is_none_or(|d| d.buffer_version != buffer.version());
                if changed_base || stale {
                    self.by_buffer.insert(id, compute_diff(&base, buffer));
                    self.base_texts.insert(id, base);
                }
            }
        }
    }

    pub fn get(&self, id: &BufferId) -> Option<&BufferDiff> {
        self.by_buffer.get(id)
    }

    /// HEAD base text for the split-diff left pane (Lathe split Left).
    pub fn base_text(&self, id: &BufferId) -> Option<&str> {
        self.base_texts.get(id).map(|s| s.as_str())
    }

    pub fn remove(&mut self, id: &BufferId) {
        self.by_buffer.remove(id);
        self.base_texts.remove(id);
    }
}

/// HEAD version of a worktree file via libgit2. `repo` should be opened
/// on the worktree root (cached per refresh cycle by the caller).
pub fn git_head_version(repo: &git2::Repository, root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let head = repo.head().ok()?;
    let commit = head.peel_to_commit().ok()?;
    let tree = commit.tree().ok()?;
    let entry = tree.get_path(rel).ok()?;
    let blob = entry.to_object(repo).ok()?.peel_to_blob().ok()?;
    String::from_utf8(blob.content().to_vec()).ok()
}

pub fn open_repo(root: &Path) -> Option<git2::Repository> {
    git2::Repository::open(root).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_is_empty() {
        let buf = Buffer::from_str("a\nb\n");
        let d = compute_diff("a\nb\n", &buf);
        assert!(d.is_empty());
    }

    #[test]
    fn added_lines() {
        let buf = Buffer::from_str("a\nb\nc\n");
        let d = compute_diff("a\nc\n", &buf);
        assert_eq!(d.hunks.len(), 1);
        assert_eq!(d.hunks[0].kind, HunkKind::Added);
        assert_eq!(d.hunks[0].buffer_rows, 1..2);
    }

    #[test]
    fn deleted_lines() {
        let buf = Buffer::from_str("a\nc\n");
        let d = compute_diff("a\nb\nc\n", &buf);
        assert_eq!(d.hunks.len(), 1);
        assert_eq!(d.hunks[0].kind, HunkKind::Deleted);
        assert_eq!(d.hunks[0].base_rows, 1..2);
    }

    #[test]
    fn modified_lines() {
        let buf = Buffer::from_str("a\nB\nc\n");
        let d = compute_diff("a\nb\nc\n", &buf);
        assert_eq!(d.hunks.len(), 1);
        assert_eq!(d.hunks[0].kind, HunkKind::Modified);
    }

    #[test]
    fn range_query() {
        let buf = Buffer::from_str("a\nB\nc\n");
        let d = compute_diff("a\nb\nc\n", &buf);
        assert_eq!(d.hunks_intersecting_rows(0..1).count(), 0);
        assert_eq!(d.hunks_intersecting_rows(0..3).count(), 1);
    }

    #[test]
    fn changed_counts() {
        let buf = Buffer::from_str("a\nB\nc\nd\n");
        let d = compute_diff("a\nb\nc\n", &buf);
        let (added, removed) = d.changed_row_counts();
        assert_eq!((added, removed), (2, 1));
    }

    #[test]
    fn git2_head_roundtrip() {
        use std::process::Command;
        let dir = std::env::temp_dir().join(format!("rext-git2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .args(args)
                .current_dir(&dir)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
        };
        git(&["init"]).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        git(&["add", "."]).unwrap();
        git(&["commit", "-m", "x"]).unwrap();
        let repo = open_repo(&dir).expect("open repo");
        let base = git_head_version(&repo, &dir, &dir.join("a.txt")).expect("head text");
        assert_eq!(base, "one\ntwo\n");
        assert!(git_head_version(&repo, &dir, &dir.join("missing.txt")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Word-level diff within one hunk (Zed `word_diff_ranges` shape):
/// tokenize into word/punct/space runs, diff with the same imara engine,
/// return (base char ranges, work char ranges). Gated like Zed: both sides
/// non-empty, <=512 bytes, <=8 lines each.
pub fn word_ranges(base: &str, work: &str) -> (Vec<std::ops::Range<usize>>, Vec<std::ops::Range<usize>>) {
    use imara_diff::{Algorithm, Diff, InternedInput};
    const MAX_LEN: usize = 512;
    const MAX_LINES: usize = 8;
    if base.is_empty() || work.is_empty() || base.len() > MAX_LEN || work.len() > MAX_LEN {
        return (Vec::new(), Vec::new());
    }
    if base.lines().count() > MAX_LINES || work.lines().count() > MAX_LINES {
        return (Vec::new(), Vec::new());
    }
    let toks_b = word_tokens(base);
    let toks_w = word_tokens(work);
    let mut input: InternedInput<&str> = InternedInput::default();
    input.update_before(toks_b.iter().copied());
    input.update_after(toks_w.iter().copied());
    let diff = Diff::compute(Algorithm::Histogram, &input);
    // Token index -> char offset.
    let off_b: Vec<usize> = {
        let mut v = vec![0usize];
        let mut o = 0usize;
        for t in &toks_b {
            o += t.len();
            v.push(o);
        }
        v
    };
    let off_w: Vec<usize> = {
        let mut v = vec![0usize];
        let mut o = 0usize;
        for t in &toks_w {
            o += t.len();
            v.push(o);
        }
        v
    };
    let mut rb: Vec<std::ops::Range<usize>> = Vec::new();
    let mut rw: Vec<std::ops::Range<usize>> = Vec::new();
    for h in diff.hunks() {
        let s0 = *off_b.get(h.before.start as usize).unwrap_or(&base.len());
        let e0 = *off_b.get(h.before.end as usize).unwrap_or(&base.len());
        let s1 = *off_w.get(h.after.start as usize).unwrap_or(&work.len());
        let e1 = *off_w.get(h.after.end as usize).unwrap_or(&work.len());
        if s0 < e0 {
            if let Some(last) = rb.last_mut() {
                if last.end >= s0 {
                    last.end = e0;
                    continue;
                }
            }
            rb.push(s0..e0);
        }
        if s1 < e1 {
            if let Some(last) = rw.last_mut() {
                if last.end >= s1 {
                    last.end = e1;
                    continue;
                }
            }
            rw.push(s1..e1);
        }
    }
    (rb, rw)
}

fn word_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut prev_kind = 3u8;
    let mut prev_char = '\0';
    let kind_of = |c: char| {
        if c.is_whitespace() {
            0u8
        } else if c.is_alphanumeric() || c == '_' {
            1u8
        } else {
            2u8
        }
    };
    for (i, c) in s.char_indices() {
        let k = kind_of(c);
        if i > 0 && (k != prev_kind || (k == 2 && c != prev_char)) {
            out.push(&s[start..i]);
            start = i;
        }
        prev_kind = k;
        prev_char = c;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}
