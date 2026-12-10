use crate::buffer::{Buffer, BufferId, Point};
use crate::diagnostics::{Diagnostic, DiagnosticEntry, Severity};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct LanguageServerConfig {
    pub language: &'static str,
    pub command: String,
    pub args: Vec<String>,
}

impl LanguageServerConfig {
    pub fn rust_analyzer() -> Self {
        Self {
            language: "rust",
            command: "rust-analyzer".into(),
            args: vec![],
        }
    }
}

fn default_configs() -> Vec<LanguageServerConfig> {
    vec![LanguageServerConfig::rust_analyzer()]
}

fn severity_of(s: Option<lsp_types::DiagnosticSeverity>) -> Severity {
    match s {
        Some(lsp_types::DiagnosticSeverity::ERROR) => Severity::Error,
        Some(lsp_types::DiagnosticSeverity::HINT) => Severity::Hint,
        Some(lsp_types::DiagnosticSeverity::INFORMATION) => Severity::Info,
        _ => Severity::Warning,
    }
}

pub fn position_to_point(buf: &Buffer, pos: lsp_types::Position) -> Point {
    let row = (pos.line as usize).min(buf.len_lines().saturating_sub(1));
    let line = buf.line(row);
    let target_utf16 = pos.character as usize;
    let mut utf16 = 0usize;
    let mut col = 0usize;
    for c in line.chars() {
        if utf16 >= target_utf16 {
            break;
        }
        utf16 += c.len_utf16();
        col += 1;
    }
    Point {
        row,
        column: col.min(buf.line_len(row)),
    }
}

pub fn range_to_points(buf: &Buffer, range: lsp_types::Range) -> std::ops::Range<Point> {
    position_to_point(buf, range.start)..position_to_point(buf, range.end)
}

fn path_to_uri(path: &Path) -> Option<lsp_types::Url> {
    lsp_types::Url::from_file_path(path).ok()
}

fn diagnostic_to_entry(
    buf: &Buffer,
    d: &lsp_types::Diagnostic,
    server_name: &str,
) -> DiagnosticEntry {
    let range = range_to_points(buf, d.range);
    DiagnosticEntry::new(
        range,
        Diagnostic {
            source: Some(format!("lsp:{server_name}")),
            code: d.code.as_ref().map(|c| match c {
                lsp_types::NumberOrString::Number(n) => n.to_string(),
                lsp_types::NumberOrString::String(s) => s.clone(),
            }),
            severity: severity_of(d.severity),
            message: d.message.clone(),
            group_id: 0,
            is_primary: true,
            is_disk_based: false,
        },
    )
}

enum ToServer {
    Open(lsp_types::Url, String, String),
    Change(lsp_types::Url, i32, String),
    Save(lsp_types::Url),
    Shutdown,
}

struct ServerHandle {
    child: Child,
    tx: Sender<ToServer>,
    server_name: String,
}

pub struct LspManager {
    configs: Vec<LanguageServerConfig>,
    servers: HashMap<&'static str, ServerHandle>,
    versions: HashMap<lsp_types::Url, i32>,
    pending: Arc<Mutex<Vec<(PathBuf, Vec<lsp_types::Diagnostic>)>>>,
    uri_to_buffer: HashMap<lsp_types::Url, BufferId>,
    path_to_uri: HashMap<PathBuf, lsp_types::Url>,
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            configs: default_configs(),
            servers: HashMap::new(),
            versions: HashMap::new(),
            pending: Arc::new(Mutex::new(Vec::new())),
            uri_to_buffer: HashMap::new(),
            path_to_uri: HashMap::new(),
        }
    }

    pub fn with_configs(configs: Vec<LanguageServerConfig>) -> Self {
        Self {
            configs,
            servers: HashMap::new(),
            versions: HashMap::new(),
            pending: Arc::new(Mutex::new(Vec::new())),
            uri_to_buffer: HashMap::new(),
            path_to_uri: HashMap::new(),
        }
    }

    fn config_for(&self, language: &str) -> Option<&LanguageServerConfig> {
        self.configs.iter().find(|c| c.language == language)
    }

    pub fn server_running(&self, language: &str) -> bool {
        self.servers.contains_key(language)
    }

    pub fn ensure_server(&mut self, language: &str, root: &Path) -> anyhow::Result<bool> {
        if self.servers.contains_key(language) {
            return Ok(true);
        }
        let cfg = self
            .config_for(language)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no LSP configured for {language}"))?;
        let handle = spawn_server(&cfg, root, self.pending.clone())?;
        self.servers.insert(cfg.language, handle);
        Ok(true)
    }

    pub fn did_open(
        &mut self,
        id: BufferId,
        buf: &Buffer,
        language: &str,
        root: &Path,
    ) -> anyhow::Result<()> {
        let Some(path) = buf.path().map(|p| p.to_path_buf()) else {
            return Ok(());
        };
        if self.path_to_uri.contains_key(&path) {
            return Ok(());
        }
        if self.ensure_server(language, root)? {
            let uri = path_to_uri(&path).ok_or_else(|| anyhow::anyhow!("path to uri"))?;
            let language_id = language.to_string();
            self.uri_to_buffer.insert(uri.clone(), id);
            self.path_to_uri.insert(path, uri.clone());
            self.versions.insert(uri.clone(), 1);
            if let Some(h) = self.servers.get(language) {
                let _ = h.tx.send(ToServer::Open(uri, language_id, full_text(buf)));
            }
        }
        Ok(())
    }

    pub fn did_change(&mut self, id: BufferId, buf: &Buffer, language: &str) {
        let Some(path) = buf.path() else { return };
        let Some(uri) = self.path_to_uri.get(path).cloned() else {
            return;
        };
        self.uri_to_buffer.insert(uri.clone(), id);
        let v = self.versions.get(&uri).copied().unwrap_or(0) + 1;
        self.versions.insert(uri.clone(), v);
        if let Some(h) = self.servers.get(language) {
            let _ = h.tx.send(ToServer::Change(uri, v, full_text(buf)));
        }
    }

    pub fn did_save(&self, buf: &Buffer, language: &str) {
        let Some(path) = buf.path() else { return };
        let Some(uri) = self.path_to_uri.get(path) else {
            return;
        };
        if let Some(h) = self.servers.get(language) {
            let _ = h.tx.send(ToServer::Save(uri.clone()));
        }
    }

    pub fn is_open(&self, path: &Path) -> bool {
        self.path_to_uri.contains_key(path)
    }

    pub fn apply_pending(
        &self,
        store: &mut crate::diagnostics::DiagnosticsStore,
        lookup: &HashMap<BufferId, BufferSnapshot>,
    ) {
        let mut by_buffer: HashMap<BufferId, Vec<DiagnosticEntry>> = HashMap::new();
        let mut pending = self.pending.lock().unwrap();
        for (path, diags) in pending.drain(..) {
            let Some(snap) = lookup
                .values()
                .find(|s| s.path.as_deref() == Some(path.as_path()))
            else {
                continue;
            };
            let entries: Vec<DiagnosticEntry> = diags
                .iter()
                .map(|d| diagnostic_to_entry_snap(&snap.lines, d, &snap.server_name))
                .collect();
            by_buffer.entry(snap.id).or_default().extend(entries);
        }
        drop(pending);
        for (id, entries) in by_buffer {
            let mut set = store.get(&id).cloned().unwrap_or_default();
            set.retain(|e| !is_lsp_entry(e));
            set.merge(entries);
            store.set(id, set);
        }
    }
}

fn is_lsp_entry(e: &DiagnosticEntry) -> bool {
    e.diagnostic
        .source
        .as_deref()
        .is_some_and(|s| s.starts_with("lsp:"))
}

#[derive(Clone, Debug)]
pub struct BufferSnapshot {
    pub id: BufferId,
    pub path: Option<PathBuf>,
    pub lines: Vec<String>,
    pub server_name: String,
}

impl BufferSnapshot {
    pub fn of(id: BufferId, buf: &Buffer, server_name: &str) -> Self {
        let mut lines = Vec::with_capacity(buf.len_lines());
        for row in 0..buf.len_lines() {
            lines.push(buf.line(row));
        }
        Self {
            id,
            path: buf.path().map(|p| p.to_path_buf()),
            lines,
            server_name: server_name.to_string(),
        }
    }
}

fn diagnostic_to_entry_snap(
    lines: &[String],
    d: &lsp_types::Diagnostic,
    server_name: &str,
) -> DiagnosticEntry {
    let start = snap_point(lines, d.range.start);
    let end = snap_point(lines, d.range.end);
    DiagnosticEntry::new(
        start..end,
        Diagnostic {
            source: Some(format!("lsp:{server_name}")),
            code: d.code.as_ref().map(|c| match c {
                lsp_types::NumberOrString::Number(n) => n.to_string(),
                lsp_types::NumberOrString::String(s) => s.clone(),
            }),
            severity: severity_of(d.severity),
            message: d.message.clone(),
            group_id: 0,
            is_primary: true,
            is_disk_based: false,
        },
    )
}

fn snap_point(lines: &[String], pos: lsp_types::Position) -> Point {
    let row = (pos.line as usize).min(lines.len().saturating_sub(1));
    let line = lines.get(row).map(|s| s.as_str()).unwrap_or("");
    let target_utf16 = pos.character as usize;
    let mut utf16 = 0usize;
    let mut col = 0usize;
    for c in line.chars() {
        if utf16 >= target_utf16 {
            break;
        }
        utf16 += c.len_utf16();
        col += 1;
    }
    Point {
        row,
        column: col.min(line.chars().count()),
    }
}

fn full_text(buf: &Buffer) -> String {
    let mut out = String::new();
    for row in 0..buf.len_lines() {
        out.push_str(&buf.line(row));
        out.push('\n');
    }
    out
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        for (_, h) in self.servers.drain() {
            let _ = h.tx.send(ToServer::Shutdown);
            let mut h = h;
            let _ = h.child.wait();
        }
    }
}

fn spawn_server(
    cfg: &LanguageServerConfig,
    root: &Path,
    pending: Arc<Mutex<Vec<(PathBuf, Vec<lsp_types::Diagnostic>)>>>,
) -> anyhow::Result<ServerHandle> {
    let mut child = Command::new(&cfg.command)
        .args(&cfg.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .current_dir(root)
        .spawn()
        .map_err(|e| anyhow::anyhow!("spawn {}: {e}", cfg.command))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stdout"))?;
    let (tx, rx): (Sender<ToServer>, Receiver<ToServer>) = channel();
    let root_uri = path_to_uri(root).ok_or_else(|| anyhow::anyhow!("root to uri"))?;
    std::thread::Builder::new()
        .name(format!("rext-lsp-{}", cfg.language))
        .spawn(move || run_client(stdin, stdout, rx, root_uri, pending))
        .map_err(|e| anyhow::anyhow!("lsp thread: {e}"))?;
    Ok(ServerHandle {
        child,
        tx,
        server_name: cfg.command.clone(),
    })
}

fn run_client(
    stdin: impl Write + Send + 'static,
    stdout: impl std::io::Read + Send + 'static,
    rx: Receiver<ToServer>,
    root_uri: lsp_types::Url,
    pending: Arc<Mutex<Vec<(PathBuf, Vec<lsp_types::Diagnostic>)>>>,
) {
    let stdin = Arc::new(Mutex::new(stdin));
    let init_stdin = stdin.clone();
    let mut reader = BufReader::new(stdout);
    let mut next_id: i32 = 1;

    let init_params = lsp_types::InitializeParams {
        process_id: Some(std::process::id()),
        root_path: None,
        root_uri: None,
        initialization_options: None,
        capabilities: lsp_types::ClientCapabilities::default(),
        trace: None,
        workspace_folders: Some(vec![lsp_types::WorkspaceFolder {
            uri: root_uri.clone(),
            name: "rext".to_string(),
        }]),
        client_info: Some(lsp_types::ClientInfo {
            name: "rext".to_string(),
            version: Some("0.1.0".to_string()),
        }),
        locale: None,
    };
    let id = next_id;
    next_id += 1;
    {
        let mut w = init_stdin.lock().unwrap();
        if write_request(
            &mut *w,
            id,
            "initialize",
            &serde_json::to_value(&init_params).unwrap_or_default(),
        )
        .is_err()
        {
            return;
        }
    }
    let mut initialized = false;
    // rust-analyzer may push window/workDoneProgress + serverInfo noise
    // before the initialize response; skip until our id arrives.
    for _ in 0..64 {
        match read_message(&mut reader) {
            Some(lsp_server::Message::Response(resp)) => {
                if resp.id == lsp_server::RequestId::from(id) && resp.error.is_none() {
                    let mut w = init_stdin.lock().unwrap();
                    let _ = write_notification(&mut *w, "initialized", &serde_json::json!({}));
                    initialized = true;
                    break;
                }
            }
            Some(_) => continue,
            None => break,
        }
    }
    if !initialized {
        return;
    }

    std::thread::Builder::new()
        .name("rext-lsp-reader".into())
        .spawn(move || {
            loop {
                match read_message(&mut reader) {
                    Some(lsp_server::Message::Notification(notif)) => {
                        if notif.method == "textDocument/publishDiagnostics" {
                            if let Ok(params) = notif
                                .extract::<lsp_types::PublishDiagnosticsParams>(
                                    "textDocument/publishDiagnostics",
                                )
                            {
                                if let Ok(path) = params.uri.to_file_path() {
                                    pending.lock().unwrap().push((path, params.diagnostics));
                                }
                            }
                        }
                    }
                    Some(_) => {}
                    None => return,
                }
            }
        })
        .ok();

    let writer_stdin = stdin.clone();
    std::thread::Builder::new()
        .name("rext-lsp-writer".into())
        .spawn(move || {
            for cmd in rx {
                let mut w = writer_stdin.lock().unwrap();
                let done = match cmd {
                    ToServer::Open(uri, lang, text) => {
                        let params = lsp_types::DidOpenTextDocumentParams {
                            text_document: lsp_types::TextDocumentItem {
                                uri: uri.clone(),
                                language_id: lang,
                                version: 1,
                                text,
                            },
                        };
                        write_notification(
                            &mut *w,
                            "textDocument/didOpen",
                            &serde_json::to_value(&params).unwrap_or_default(),
                        )
                        .is_err()
                    }
                    ToServer::Change(uri, version, text) => {
                        let params = lsp_types::DidChangeTextDocumentParams {
                            text_document: lsp_types::VersionedTextDocumentIdentifier {
                                uri: uri.clone(),
                                version,
                            },
                            content_changes: vec![lsp_types::TextDocumentContentChangeEvent {
                                range: None,
                                range_length: None,
                                text,
                            }],
                        };
                        write_notification(
                            &mut *w,
                            "textDocument/didChange",
                            &serde_json::to_value(&params).unwrap_or_default(),
                        )
                        .is_err()
                    }
                    ToServer::Save(uri) => {
                        let params = lsp_types::DidSaveTextDocumentParams {
                            text_document: lsp_types::TextDocumentIdentifier { uri: uri.clone() },
                            text: None,
                        };
                        write_notification(
                            &mut *w,
                            "textDocument/didSave",
                            &serde_json::to_value(&params).unwrap_or_default(),
                        )
                        .is_err()
                    }
                    ToServer::Shutdown => {
                        let _ =
                            write_request(&mut *w, next_id, "shutdown", &serde_json::json!(null));
                        let _ = write_notification(&mut *w, "exit", &serde_json::json!(null));
                        true
                    }
                };
                if done {
                    return;
                }
            }
        })
        .ok();
}

fn write_request(
    w: &mut impl Write,
    id: i32,
    method: &str,
    params: &serde_json::Value,
) -> std::io::Result<()> {
    let req = lsp_server::Request {
        id: lsp_server::RequestId::from(id),
        method: method.to_string(),
        params: params.clone(),
    };
    lsp_server::Message::Request(req).write(w)
}

fn write_notification(
    w: &mut impl Write,
    method: &str,
    params: &serde_json::Value,
) -> std::io::Result<()> {
    let notif = lsp_server::Notification {
        method: method.to_string(),
        params: params.clone(),
    };
    lsp_server::Message::Notification(notif).write(w)
}

fn read_message(reader: &mut BufReader<impl std::io::Read>) -> Option<lsp_server::Message> {
    use std::io::BufRead;
    let mut header = String::new();
    let mut len: Option<usize> = None;
    loop {
        header.clear();
        let n = reader.read_line(&mut header).ok()?;
        if n == 0 {
            return None;
        }
        let h = header.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some(rest) = h.strip_prefix("Content-Length:") {
            len = rest.trim().parse().ok();
        }
    }
    let len = len?;
    let mut body = vec![0u8; len];
    use std::io::Read;
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::DiagnosticSet;

    fn has_rust_analyzer() -> bool {
        std::process::Command::new("rust-analyzer")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn live_rust_analyzer_publish_diagnostics() {
        if !has_rust_analyzer() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("rext-lsp-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"e2e\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/main.rs"),
            "fn main() {\n    let x: i32 = \"boom\";\n    println!(\"{x}\");\n}\n",
        )
        .unwrap();
        let mut mgr = LspManager::new();
        mgr.ensure_server("rust", &dir)
            .expect("spawn rust-analyzer");
        let path = dir.join("src/main.rs");
        let uri = path_to_uri(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        mgr.servers
            .get("rust")
            .unwrap()
            .tx
            .send(ToServer::Open(uri.clone(), "rust".into(), text))
            .unwrap();
        let mut got: Option<Vec<lsp_types::Diagnostic>> = None;
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let items = mgr.pending.lock().unwrap().drain(..).collect::<Vec<_>>();
            for (p, diags) in items {
                if p == path && !diags.is_empty() {
                    got = Some(diags);
                    break;
                }
            }
            if got.is_some() {
                break;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        let diags = got.expect("rust-analyzer should publish diagnostics for type error");
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("mismatch") || d.message.contains("expected")),
            "unexpected diagnostics: {diags:?}"
        );
    }

    #[test]
    fn lsp_position_utf16() {
        let buf = Buffer::from_str("héllo\nworld\n");
        let p = position_to_point(
            &buf,
            lsp_types::Position {
                line: 0,
                character: 2,
            },
        );
        assert_eq!(p, Point { row: 0, column: 2 });
        let p = position_to_point(
            &buf,
            lsp_types::Position {
                line: 5,
                character: 99,
            },
        );
        assert_eq!(p.row, 2);
    }

    #[test]
    fn lsp_diagnostic_source_tagged() {
        let buf = Buffer::from_str("fn main() {}\n");
        let d = lsp_types::Diagnostic {
            range: lsp_types::Range {
                start: lsp_types::Position {
                    line: 0,
                    character: 0,
                },
                end: lsp_types::Position {
                    line: 0,
                    character: 2,
                },
            },
            severity: Some(lsp_types::DiagnosticSeverity::ERROR),
            code: None,
            code_description: None,
            source: Some("rust-analyzer".into()),
            message: "boom".into(),
            related_information: None,
            tags: None,
            data: None,
        };
        let e = diagnostic_to_entry(&buf, &d, "rust-analyzer");
        assert_eq!(e.diagnostic.source.as_deref(), Some("lsp:rust-analyzer"));
        assert_eq!(e.diagnostic.severity, Severity::Error);
        assert_eq!(e.range.start, Point { row: 0, column: 0 });
        let set = DiagnosticSet::new(vec![e]);
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn lsp_pending_merge_replaces_old_lsp_entries() {
        let mut store = crate::diagnostics::DiagnosticsStore::default();
        let buf = Buffer::from_str("fn main() {}\n");
        let old = diagnostic_to_entry(
            &buf,
            &lsp_types::Diagnostic {
                range: lsp_types::Range {
                    start: lsp_types::Position {
                        line: 0,
                        character: 0,
                    },
                    end: lsp_types::Position {
                        line: 0,
                        character: 2,
                    },
                },
                severity: Some(lsp_types::DiagnosticSeverity::WARNING),
                code: None,
                code_description: None,
                source: None,
                message: "old".into(),
                related_information: None,
                tags: None,
                data: None,
            },
            "rust-analyzer",
        );
        store.set(BufferId(7), DiagnosticSet::new(vec![old]));
        let mgr = LspManager::new();
        mgr.pending.lock().unwrap().push((
            PathBuf::from("/tmp/x.rs"),
            vec![lsp_types::Diagnostic {
                range: lsp_types::Range {
                    start: lsp_types::Position {
                        line: 0,
                        character: 3,
                    },
                    end: lsp_types::Position {
                        line: 0,
                        character: 5,
                    },
                },
                severity: Some(lsp_types::DiagnosticSeverity::ERROR),
                code: None,
                code_description: None,
                source: None,
                message: "new".into(),
                related_information: None,
                tags: None,
                data: None,
            }],
        ));
        let mut lookup = HashMap::new();
        lookup.insert(
            BufferId(7),
            BufferSnapshot {
                id: BufferId(7),
                path: Some(PathBuf::from("/tmp/x.rs")),
                lines: vec!["fn main() {}".into()],
                server_name: "rust-analyzer".into(),
            },
        );
        mgr.apply_pending(&mut store, &lookup);
        let set = store.get(&BufferId(7)).unwrap();
        assert_eq!(set.len(), 1);
        assert_eq!(set.iter().next().unwrap().diagnostic.message, "new");
    }
}
