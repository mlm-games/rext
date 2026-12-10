use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct IgnoreStack {
    repo_root: Option<Arc<Path>>,
    top: Arc<IgnoreEntry>,
}

#[derive(Debug)]
enum IgnoreEntry {
    None,
    Global {
        ignore: Arc<Gitignore>,
    },
    RepoExclude {
        ignore: Arc<Gitignore>,
        parent: Arc<IgnoreEntry>,
    },
    Some {
        abs_base: Arc<Path>,
        ignore: Arc<Gitignore>,
        parent: Arc<IgnoreEntry>,
    },
    All,
}

impl IgnoreStack {
    pub fn none() -> Self {
        Self {
            repo_root: None,
            top: Arc::new(IgnoreEntry::None),
        }
    }

    pub fn all() -> Self {
        Self {
            repo_root: None,
            top: Arc::new(IgnoreEntry::All),
        }
    }

    pub fn global(ignore: Arc<Gitignore>) -> Self {
        Self {
            repo_root: None,
            top: Arc::new(IgnoreEntry::Global { ignore }),
        }
    }

    fn append_gitignore(self, abs_base: Arc<Path>, ignore: Arc<Gitignore>) -> Self {
        let top = match self.top.as_ref() {
            IgnoreEntry::All => self.top.clone(),
            _ => Arc::new(IgnoreEntry::Some {
                abs_base,
                ignore,
                parent: self.top.clone(),
            }),
        };
        Self {
            repo_root: self.repo_root,
            top,
        }
    }

    fn append_repo_exclude(self, ignore: Arc<Gitignore>) -> Self {
        let top = match self.top.as_ref() {
            IgnoreEntry::All => self.top.clone(),
            _ => Arc::new(IgnoreEntry::RepoExclude {
                ignore,
                parent: self.top.clone(),
            }),
        };
        Self {
            repo_root: self.repo_root,
            top,
        }
    }

    pub fn is_abs_path_ignored(&self, abs_path: &Path, is_dir: bool) -> bool {
        if is_dir && abs_path.file_name() == Some(OsStr::new(".git")) {
            return true;
        }
        match self.top.as_ref() {
            IgnoreEntry::None => false,
            IgnoreEntry::All => true,
            IgnoreEntry::Global { ignore } => {
                matches!(ignore.matched(abs_path, is_dir), ignore::Match::Ignore(_))
            }
            IgnoreEntry::RepoExclude { ignore, parent } => {
                if !abs_path.starts_with(ignore.path()) {
                    return Self {
                        repo_root: self.repo_root.clone(),
                        top: parent.clone(),
                    }
                    .is_abs_path_ignored(abs_path, is_dir);
                }
                match ignore.matched(abs_path, is_dir) {
                    ignore::Match::Ignore(_) => true,
                    ignore::Match::Whitelist(_) => false,
                    ignore::Match::None => Self {
                        repo_root: self.repo_root.clone(),
                        top: parent.clone(),
                    }
                    .is_abs_path_ignored(abs_path, is_dir),
                }
            }
            IgnoreEntry::Some {
                abs_base,
                ignore,
                parent,
            } => {
                if !abs_path.starts_with(abs_base.as_ref()) {
                    return Self {
                        repo_root: self.repo_root.clone(),
                        top: parent.clone(),
                    }
                    .is_abs_path_ignored(abs_path, is_dir);
                }
                match ignore.matched(abs_path, is_dir) {
                    ignore::Match::Ignore(_) => true,
                    ignore::Match::Whitelist(_) => false,
                    ignore::Match::None => Self {
                        repo_root: self.repo_root.clone(),
                        top: parent.clone(),
                    }
                    .is_abs_path_ignored(abs_path, is_dir),
                }
            }
        }
    }
}

fn gitignore_at(dir: &Path, name: &str) -> Option<Arc<Gitignore>> {
    let file = dir.join(name);
    if !file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(dir);
    builder.add(file);
    builder.build().ok().map(Arc::new)
}

pub fn stack_for_root(root: &Path) -> IgnoreStack {
    let mut stack = IgnoreStack::none();
    let (global, _) = Gitignore::global();
    if !global.is_empty() {
        stack = IgnoreStack {
            repo_root: None,
            top: Arc::new(IgnoreEntry::Global {
                ignore: Arc::new(global),
            }),
        };
    }
    if let Some(exclude) = gitignore_at(&root.join(".git").join("info"), "exclude") {
        stack = stack.append_repo_exclude(exclude);
    }
    if let Some(gi) = gitignore_at(root, ".gitignore") {
        let base: Arc<Path> = root.into();
        stack = stack.append_gitignore(base, gi);
    }
    stack
}

pub fn stack_for_dir(parent: &IgnoreStack, dir: &Path) -> IgnoreStack {
    match gitignore_at(dir, ".gitignore") {
        Some(gi) => parent.clone().append_gitignore(dir.into(), gi),
        None => parent.clone(),
    }
}

pub struct WorktreeWatcher {
    _watcher: notify::RecommendedWatcher,
    rx: Receiver<()>,
    events: Arc<Mutex<usize>>,
    pub root: PathBuf,
}

impl WorktreeWatcher {
    pub fn watch(root: &Path, on_event: impl Fn() + Send + Sync + 'static) -> anyhow::Result<Self> {
        let (tx, rx) = channel::<()>();
        let events = Arc::new(Mutex::new(0usize));
        let events_cb = events.clone();
        let on_event = Arc::new(on_event);
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if res.is_ok() {
                    *events_cb.lock().unwrap() += 1;
                    let _ = tx.send(());
                    (on_event)();
                }
            })?;
        use notify::Watcher;
        watcher.watch(root, notify::RecursiveMode::Recursive)?;
        Ok(Self {
            _watcher: watcher,
            rx,
            events,
            root: root.to_path_buf(),
        })
    }

    pub fn drain(&self) -> usize {
        let mut n = 0;
        while self.rx.try_recv().is_ok() {
            n += 1;
        }
        if n > 0 {
            *self.events.lock().unwrap() = 0;
        }
        n
    }

    pub fn pending(&self) -> usize {
        *self.events.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, contents: &str) {
        std::fs::write(dir.join(name), contents).unwrap();
    }

    #[test]
    fn git_dir_always_ignored() {
        let stack = IgnoreStack::none();
        assert!(stack.is_abs_path_ignored(Path::new("/r/.git"), true));
        assert!(!stack.is_abs_path_ignored(Path::new("/r/.git"), false));
        assert!(!stack.is_abs_path_ignored(Path::new("/r/src"), true));
    }

    #[test]
    fn gitignore_and_negation() {
        let dir = std::env::temp_dir().join(format!("rext-ignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, ".gitignore", "*.log\n/target/\n!keep.log\n");
        let stack = stack_for_root(&dir);
        assert!(stack.is_abs_path_ignored(&dir.join("a.log"), false));
        assert!(!stack.is_abs_path_ignored(&dir.join("keep.log"), false));
        assert!(stack.is_abs_path_ignored(&dir.join("target"), true));
        assert!(!stack.is_abs_path_ignored(&dir.join("src"), true));
        assert!(!stack.is_abs_path_ignored(&dir.join("src/main.rs"), false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_gitignore_scopes_to_dir() {
        let dir = std::env::temp_dir().join(format!("rext-ignore-n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        write(&dir, ".gitignore", "*.log\n");
        write(&dir.join("sub"), ".gitignore", "*.tmp\n");
        let root_stack = stack_for_root(&dir);
        let sub_stack = stack_for_dir(&root_stack, &dir.join("sub"));
        assert!(sub_stack.is_abs_path_ignored(&dir.join("sub/a.tmp"), false));
        assert!(sub_stack.is_abs_path_ignored(&dir.join("sub/a.log"), false));
        assert!(root_stack.is_abs_path_ignored(&dir.join("a.log"), false));
        assert!(!root_stack.is_abs_path_ignored(&dir.join("sub/a.tmp"), false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn watcher_fires_on_write() {
        let dir = std::env::temp_dir().join(format!("rext-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let w = WorktreeWatcher::watch(&dir, || {}).unwrap();
        assert_eq!(w.drain(), 0);
        write(&dir, "a.txt", "hi");
        let mut n = 0;
        for _ in 0..100 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            n += w.drain();
            if n > 0 {
                break;
            }
        }
        assert!(n > 0, "expected watcher event for new file");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
