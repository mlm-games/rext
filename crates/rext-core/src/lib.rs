//! UI-free editing core.
//! History captures inverses at apply (Renamite-style), never full rope clones.

mod buffer;
mod diagnostics;
mod diff;
mod display_map;
pub mod git;
mod history;
pub mod lsp;
mod search;
mod selection;
mod snippet;
mod syntax;
mod tasks;
mod workspace;
pub mod worktree;

pub use buffer::{Buffer, BufferId, Point};
pub use diagnostics::{Diagnostic, DiagnosticEntry, DiagnosticSet, DiagnosticsStore, Severity};
pub use diff::{
    BufferDiff, DiffHunk, DiffStore, HunkKind, compute_diff, git_head_version, open_repo,
    word_ranges,
};
pub use display_map::{DisplayMap, DisplayPoint, SoftWrap};
pub use history::{Edit, History};
pub use lsp::{BufferSnapshot, LspManager, position_to_point, range_to_points};
pub use search::{PathMatcher, SearchHit, SearchOptions, SearchQuery, search_project};
pub use selection::{Selection, SelectionGoal, Selections};
pub use snippet::{Snippet, SnippetError, TabStop};
pub use syntax::{HIGHLIGHT_NAMES, Scope, SyntaxRegistry};
pub use tasks::{
    ResolvedTask, TaskContext, TaskId, TaskInventory, TaskTemplate, VariableName, load_vscode_tasks,
};
pub use workspace::{BufferHandle, Cmd, EditorTab, Workspace, clamp_point_pub};
pub use worktree::{IgnoreStack, WorktreeWatcher, stack_for_dir, stack_for_root};
