use rext_core::{Buffer, Cmd, Workspace, compute_diff};

#[test]
fn edit_save_rediff_cycle() {
    // Simulate the diff-view edit path: open, SetCaret, Insert, Save,
    // re-diff. Verifies exec_on_buffer-less flow through Workspace::exec.
    let dir = std::env::temp_dir().join("rext-diff-cycle");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("f.txt");
    std::fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
    let base = "alpha\nbeta\ngamma\n";

    let mut ws = Workspace::new(dir.clone(), Some(path.clone()));
    ws.exec(
        Cmd::SetCaret {
            point: rext_core::Point { row: 1, column: 4 },
            extend: false,
        },
        false,
    );
    ws.exec(Cmd::Insert("XXX".into()), false);
    ws.exec(Cmd::Save, false);

    let h = ws.active().unwrap();
    assert_eq!(h.buffer.line(1), "betaXXX");
    let d = compute_diff(base, &h.buffer);
    assert_eq!(d.hunks.len(), 1);
    assert!(d.hunks[0].buffer_rows.contains(&1));
    assert!(d.hunks[0].base_rows.contains(&1));
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "alpha\nbetaXXX\ngamma\n"
    );

    // exec_on_buffer targets a non-active buffer.
    let other = dir.join("g.txt");
    std::fs::write(&other, "one\ntwo\n").unwrap();
    let b = Buffer::open(&other).unwrap();
    let oid = ws.open_buffer(b);
    ws.select_tab(0);
    assert!(ws.exec_on_buffer(oid, Cmd::Insert("ZZ".into()), false));
    assert_eq!(ws.buffers.get(&oid).unwrap().buffer.line(0), "ZZone");

    // Undo restores through the same path.
    assert!(ws.exec_on_buffer(oid, Cmd::Undo, false));
    assert_eq!(ws.buffers.get(&oid).unwrap().buffer.line(0), "one");
    let _ = std::fs::remove_dir_all(&dir);
}
