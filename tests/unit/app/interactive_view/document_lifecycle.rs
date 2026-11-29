//! Retained document, side loading, and pair lifecycle behavior.

use super::*;

#[test]
fn single_side_edits_undo_redo_and_repeated_saves_use_fresh_fingerprints() {
    let root = std::env::temp_dir().join(format!("versus-single-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("only.txt");
    std::fs::write(&path, "old\n").unwrap();
    let mut view = InteractiveView {
        editing: true,
        ..Default::default()
    };
    view.register_file(path.clone(), load_working_file(Some(&path)).unwrap());
    view.open_side(0, Some(path.clone()));
    view.workspace
        .edit_bytes(TwoWaySide::Left, 0..0, "first ".into())
        .unwrap();
    view.selected_side = 0;
    view.move_history(false);
    assert_eq!(view.working_text(0), Some("old\n"));
    view.move_history(true);
    assert_eq!(view.working_text(0), Some("first old\n"));
    let ctx = egui::Context::default();
    view.save_sides(vec![0]);
    settle_save(&mut view, &ctx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first old\n");
    assert!(!view.workspace.is_dirty(TwoWaySide::Left));
    view.workspace.set_text(TwoWaySide::Left, "second\n");
    view.save_sides(vec![0]);
    settle_save(&mut view, &ctx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "second\n");
    assert!(!view.workspace.is_dirty(TwoWaySide::Left));
    let _ = std::fs::remove_dir_all(root);
}
#[test]
fn pending_or_failed_peer_load_preserves_healthy_side_editor_and_history() {
    let mut view = partial_view(PathBuf::from("left.txt"), "left\n");
    view.workspace
        .edit_bytes(TwoWaySide::Left, 0..0, "edited ".into())
        .unwrap();
    view.selected_side = 0;
    view.scroll[0] = 37.0;
    let editor = egui::Id::new(("two-way-edit", view.side_generation[0], 0usize));
    let (sender, receiver) = mpsc::channel();
    view.side_sources[1] = Some(PathBuf::from("missing.txt"));
    view.side_generation[1] = view.side_generation[1].wrapping_add(1);
    view.activate_side_workspace();
    view.side_loading[1] = Some(SideLoad {
        receiver,
        path: PathBuf::from("missing.txt"),
    });
    assert_eq!(view.working_text(0), Some("edited left\n"));
    assert_eq!(view.scroll[0], 37.0);
    assert_eq!(
        editor,
        egui::Id::new(("two-way-edit", view.side_generation[0], 0usize))
    );
    view.move_history(false);
    assert_eq!(view.working_text(0), Some("left\n"));
    view.move_history(true);
    assert_eq!(view.working_text(0), Some("edited left\n"));
    sender.send(Err("unavailable".into())).unwrap();
    view.poll(&egui::Context::default());
    assert!(
        view.error
            .as_deref()
            .is_some_and(|error| error.contains("unavailable"))
    );
    assert_eq!(view.working_text(0), Some("edited left\n"));
    assert!(!view.has_actual_pair());
    let ctx = egui::Context::default();
    frame(&mut view, &ctx, vec![]).drop_without_applying_deltas();
    assert!(ctx.read_response(editor).is_some());
    assert!(
        ctx.read_response(egui::Id::new((
            "two-way-edit",
            view.side_generation[1],
            1usize,
        )))
        .is_none()
    );
}
#[test]
fn cached_side_reopen_promotes_to_a_canonical_pair() {
    let mut view = InteractiveView {
        editing: true,
        ..Default::default()
    };
    for (side, text) in ["left\n", "right\n"].into_iter().enumerate() {
        let path = PathBuf::from(if side == 0 { "left.txt" } else { "right.txt" });
        view.register_file(
            path.clone(),
            WorkingFile {
                identity: None,
                path: Some(path),
                content: versus::DocumentText::new(text),
                encoding: versus::TextEncoding::Utf8 { bom: false },
                fingerprint: versus::FileFingerprint::Bytes(text.as_bytes().into()),
            },
        );
    }
    view.open_sources([None, None]);
    view.open_sources([
        Some(PathBuf::from("left.txt")),
        Some(PathBuf::from("right.txt")),
    ]);
    assert_eq!(
        view.pair_paths().unwrap(),
        &[PathBuf::from("left.txt"), PathBuf::from("right.txt")]
    );
    assert!(view.has_actual_pair() && view.workspace.active().is_some());
    view.set_run_diff(true);
    assert!(view.loaded_pair_comparison().is_none());
}

#[test]
#[ignore = "manual peak RSS measurement with a 32 MiB working file"]
fn large_document_snapshot_peak_rss() {
    let dir = std::env::temp_dir().join(format!("versus-memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = [dir.join("large"), dir.join("empty")];
    let mut output = std::fs::File::create(&paths[0]).unwrap();
    for _ in 0..512 {
        std::io::Write::write_all(&mut output, &[b'x'; 65536]).unwrap();
    }
    drop(output);
    std::fs::write(&paths[1], "").unwrap();
    let mut view = InteractiveView::default();
    for path in &paths {
        view.register_file(path.clone(), load_working_file(Some(path)).unwrap());
    }
    view.activate_pair(paths.clone());
    let original = view.export_working_files();
    view.workspace
        .edit_bytes(TwoWaySide::Left, 0..1, "y".into())
        .unwrap();
    view.invalidate_diff();
    let edited = view.export_working_files();
    assert_eq!(original[&paths[0]].text().as_bytes()[0], b'x');
    assert_eq!(edited[&paths[0]].text().as_bytes()[0], b'y');
    assert!(edited[&paths[0]].is_dirty());
    std::hint::black_box((original, edited, view));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn alternate_paths_edit_one_document_and_export_immutable_versions() {
    let mut view = view("original", "peer");
    let path = PathBuf::from("left.rs");
    let alias = PathBuf::from("other-spelling.rs");
    let original = view.export_working_files()[&path].clone();
    view.register_file(alias.clone(), original.clone());
    view.activate_pair([path.clone(), alias.clone()]);
    view.workspace.set_text(TwoWaySide::Right, "edited");
    assert_eq!(view.workspace.text(TwoWaySide::Left), "edited");
    let files = view.export_working_files();
    assert_eq!(files[&alias].path.as_ref(), Some(&path));
    assert!(Arc::ptr_eq(
        &files[&alias].content.snapshot(),
        &files[&path].content.snapshot()
    ));
    let (versus::FileFingerprint::Bytes(old), versus::FileFingerprint::Bytes(current)) =
        (&original.fingerprint, &files[&alias].fingerprint)
    else {
        panic!("expected loaded fingerprints")
    };
    assert!(Arc::ptr_eq(old, current));
    assert!(view.workspace.undo());
    assert_eq!(original.text(), "original");
    assert_eq!(files[&alias].text(), "edited");
    assert!(!view.any_dirty());
}

#[test]
fn first_save_promotes_the_document_that_owns_the_batch_and_live_edits() {
    let native = PathBuf::from("New.txt");
    let provisional = PathBuf::from("physical/new.txt");
    let canonical = PathBuf::from("physical/New.txt");
    let alias = PathBuf::from("second-path");
    let mut missing = WorkingFile::empty(Some(native.clone()));
    missing.identity = Some(provisional.clone());
    let mut view = InteractiveView::default();
    view.register_file(native.clone(), missing.clone());
    view.open_side(0, Some(native.clone()));
    let id = view.active_file(0).unwrap().id;
    let preview = preview_for(&view, &[("New.txt", 0..0, "written")]);
    view.apply_search_preview(&preview).unwrap();

    let mut saved = view.export_working_files()[&native].clone();
    saved.identity = Some(canonical.clone());
    saved.fingerprint = versus::FileFingerprint::Bytes(b"written".as_slice().into());
    saved.content.mark_saved_text(saved.content.snapshot());
    view.workspace.set_text(TwoWaySide::Left, "later");
    // An alias loader can see the published bytes before the save reply arrives.
    let mut loaded = saved.clone();
    loaded.path = Some(alias.clone());
    view.register_file(alias.clone(), loaded);
    view.open_side(1, Some(alias.clone()));

    let before = view.folder_revision_signature();
    assert!(
        view.update_saved_files(&BTreeMap::from([(native.clone(), saved)]))
            .is_empty()
    );
    assert!(view.folder_revision_signature() > before);
    assert_eq!(view.documents.len(), 1);
    assert_eq!(view.active_file(0).unwrap().id, id);
    assert_eq!(view.active_file(1).unwrap().id, id);
    assert_eq!(view.working_text(1), Some("later"));
    assert!(view.is_side_dirty(0));
    let revisions = view.folder_document_revisions();
    assert_eq!(revisions.len(), 1);
    assert_eq!(
        revisions[&canonical],
        view.workspace.retained(id).revision()
    );
    // A stale load completing in the reverse order must not resurrect the old owner.
    view.register_file(PathBuf::from("delayed"), missing);
    let exported = view.export_working_files();
    assert!(!exported.contains_key(&provisional));
    for file in exported.values() {
        assert_eq!(file.identity_key(), canonical);
        assert_eq!(file.content.baseline(), "written");
        assert_eq!(file.text(), "later");
    }
    view.move_history(false);
    assert!(!view.any_dirty());
    view.undo_batch(false).unwrap();
    assert_eq!(view.working_text(1), Some(""));
    assert!(view.any_dirty());
    view.undo_batch(true).unwrap();
    assert!(!view.any_dirty());
    let preview = preview_for(&view, &[("second-path", 0..7, "next")]);
    view.apply_search_preview(&preview).unwrap();
    assert_eq!(view.working_text(0), Some("next"));
}

#[test]
fn first_save_of_mixed_case_missing_path_keeps_the_pane_saveable() {
    let root = std::env::temp_dir().join(format!("versus-missing-save-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("NewFile.txt");
    let _ = std::fs::remove_file(&path);
    let mut view = InteractiveView {
        editing: true,
        ..Default::default()
    };
    let missing = load_working_file(Some(&path)).unwrap();
    #[cfg(windows)]
    let provisional = missing.identity_key();
    view.register_file(path.clone(), missing);
    view.open_side(0, Some(path.clone()));
    let id = view.active_file(0).unwrap().id;
    let ctx = egui::Context::default();
    for text in ["first", "second"] {
        view.workspace.set_text(TwoWaySide::Left, text);
        assert!(view.can_save_side(0));
        view.save_sides(vec![0]);
        settle_save(&mut view, &ctx);
        assert_eq!(view.active_file(0).unwrap().id, id);
        assert_eq!(view.documents.len(), 1);
        assert!(!view.any_dirty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(
            view.export_working_files()[&path].identity_key(),
            std::fs::canonicalize(&path).unwrap()
        );
    }
    #[cfg(windows)]
    assert_ne!(
        view.export_working_files()[&path].identity_key(),
        provisional
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn case_alias_save_rekeys_an_existing_document_without_replacing_its_owner() {
    let native = PathBuf::from("original.txt");
    let original = PathBuf::from("physical/Original.txt");
    let published = PathBuf::from("physical/original.txt");
    let mut view = InteractiveView::default();
    let mut file = WorkingFile::empty(Some(native.clone()));
    file.identity = Some(original.clone());
    file.content = versus::DocumentText::new("old");
    file.fingerprint = versus::FileFingerprint::Bytes(b"old".as_slice().into());
    view.register_file(native.clone(), file.clone());
    view.open_side(0, Some(native.clone()));
    let id = view.active_file(0).unwrap().id;
    view.workspace.set_text(TwoWaySide::Left, "saved");
    let mut saved = view.export_working_files()[&native].clone();
    saved.identity = Some(published.clone());
    saved.fingerprint = versus::FileFingerprint::Bytes(b"saved".as_slice().into());
    saved.content.mark_saved_text(saved.content.snapshot());
    assert!(
        view.update_saved_files(&BTreeMap::from([(native.clone(), saved)]))
            .is_empty()
    );
    view.register_file(PathBuf::from("delayed"), file);
    assert_eq!(view.active_file(0).unwrap().id, id);
    assert_eq!(view.documents.len(), 1);
    assert_eq!(
        view.export_working_files()[&native].identity_key(),
        published
    );
    assert_eq!(view.working_text(0), Some("saved"));
    assert!(!view.any_dirty());
    view.move_history(false);
    assert_eq!(view.working_text(0), Some("old"));
    assert!(view.any_dirty());
}

#[test]
fn first_save_reports_independently_edited_alias_and_preserves_both_histories() {
    let path = PathBuf::from("New.txt");
    let alias = PathBuf::from("alias.txt");
    let mut missing = WorkingFile::empty(Some(path.clone()));
    missing.identity = Some("physical/new.txt".into());
    let mut view = InteractiveView::default();
    view.register_file(path.clone(), missing);
    view.open_side(0, Some(path.clone()));
    view.workspace.set_text(TwoWaySide::Left, "written");
    let mut saved = view.export_working_files()[&path].clone();
    saved.identity = Some("physical/New.txt".into());
    saved.fingerprint = versus::FileFingerprint::Bytes(b"written".as_slice().into());
    saved.content.mark_saved_text(saved.content.snapshot());
    let mut loaded = saved.clone();
    loaded.path = Some(alias.clone());
    view.register_file(alias.clone(), loaded);
    view.open_side(1, Some(alias));
    view.workspace.set_text(TwoWaySide::Right, "alias edit");
    view.workspace.set_text(TwoWaySide::Left, "original edit");

    let conflicts = view.update_saved_files(&BTreeMap::from([(path, saved)]));
    assert_eq!(conflicts.len(), 1);
    assert_eq!(view.working_text(0), Some("original edit"));
    assert_eq!(view.working_text(1), Some("alias edit"));
    for side in [0, 1] {
        assert!(view.side_has_file(side));
        view.selected_side = side;
        view.move_history(false);
        assert!(!view.is_side_dirty(side));
    }
}
