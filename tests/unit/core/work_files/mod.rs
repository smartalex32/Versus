use super::*;
use crate::core::DirectoryEntryKind;
use std::fs;
fn temp(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("versus-work-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    fs::canonicalize(path).unwrap()
}
#[test]
fn utf16_and_external_changes_are_preserved_and_detected() {
    let root = temp("utf16");
    let file = root.join("a.txt");
    fs::write(&file, [0xff, 0xfe, b'h', 0, b'i', 0, b'\r', 0, b'\n', 0]).unwrap();
    let mut working = load_working_file(Some(&file)).unwrap();
    assert_eq!(working.text(), "hi\r\n");
    working.content.set_text(format!("{}!", working.text()));
    save_working_file(&mut working).unwrap();
    assert_eq!(&fs::read(&file).unwrap()[..2], &[0xff, 0xfe]);
    fs::write(&file, "outside").unwrap();
    working.content.set_text(format!("{}?", working.text()));
    assert!(save_working_file(&mut working).is_err());
    let _ = fs::remove_dir_all(root);
}
#[test]
fn directory_listing_is_one_level_and_metadata_only() {
    let root = temp("listing");
    let left = root.join("left");
    let right = root.join("right");
    fs::create_dir_all(left.join("nested")).unwrap();
    fs::create_dir_all(&right).unwrap();
    fs::write(left.join("nested/secret"), b"x").unwrap();
    fs::write(left.join("a"), b"left").unwrap();
    fs::write(right.join("b"), b"right").unwrap();
    let entries = directory_entries_at(&left, &right, Path::new("")).unwrap();
    assert_eq!(entries.len(), 3);
    assert!(
        entries
            .iter()
            .all(|entry| entry.relative_path.components().count() == 1)
    );
    let _ = fs::remove_dir_all(root);
}
#[test]
fn single_root_listing_does_not_need_or_invent_a_peer() {
    let root = temp("single-listing");
    fs::create_dir_all(root.join("directory")).unwrap();
    fs::write(root.join("file.txt"), b"metadata only").unwrap();
    let entries = directory_entries_for_root(&root, Path::new("")).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].side.kind, DirectoryEntryKind::Directory);
    assert!(
        entries
            .iter()
            .all(|entry| entry.relative_path.parent() == Some(Path::new("")))
    );
    let _ = fs::remove_dir_all(root);
}
#[test]
fn one_sided_directory_remains_browsable_when_peer_is_regular_file() {
    let root = temp("type-mismatch");
    let left = root.join("left");
    let right = root.join("right");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(right.join("node")).unwrap();
    fs::write(left.join("node"), b"not a directory").unwrap();
    fs::write(right.join("node/child"), b"child").unwrap();
    let entries = directory_entries_at(&left, &right, Path::new("node")).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries[0].left.is_none());
    assert_eq!(
        entries[0].right.as_ref().unwrap().kind,
        DirectoryEntryKind::File
    );
    let _ = fs::remove_dir_all(root);
}
#[test]
fn missing_save_parent_is_created_without_losing_the_destination() {
    let root = temp("nested-save");
    let destination = root.join("new/nested/file.txt");
    let mut file = load_working_file(Some(destination.as_path())).unwrap();
    file.content.set_text("created\n");
    save_working_file(&mut file).unwrap();
    assert_eq!(fs::read_to_string(destination).unwrap(), "created\n");
    let _ = fs::remove_dir_all(root);
}
#[test]
fn working_file_key_is_lexical_and_does_not_require_the_path_to_exist() {
    assert_eq!(
        working_file_key(Path::new("missing/./tree/../file.txt")),
        PathBuf::from("missing/file.txt")
    );
    assert_eq!(
        working_file_key(Path::new("../../missing")),
        PathBuf::from("../../missing")
    );
}
#[cfg(unix)]
#[test]
fn save_rejects_a_parent_alias_that_changes_physical_destination() {
    use std::os::unix::fs::symlink;
    let root = temp("changed-parent");
    let first = root.join("first");
    let second = root.join("second");
    let link = root.join("link");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    fs::write(first.join("file.txt"), "first").unwrap();
    fs::write(second.join("file.txt"), "second").unwrap();
    symlink(&first, &link).unwrap();
    let alias = link.join("file.txt");
    let mut file = load_working_file(Some(alias.as_path())).unwrap();
    fs::remove_file(&link).unwrap();
    symlink(&second, &link).unwrap();
    file.content.set_text("edited");
    assert!(save_working_file(&mut file).is_err());
    assert_eq!(
        fs::read_to_string(second.join("file.txt")).unwrap(),
        "second"
    );
    let _ = fs::remove_dir_all(root);
}
#[cfg(unix)]
#[test]
fn symlink_relative_parent_is_never_followed_when_listing_children() {
    use std::os::unix::fs::symlink;
    let root = temp("symlink-parent");
    let left = root.join("left");
    let right = root.join("right");
    let external = root.join("external");
    fs::create_dir_all(external.join("deeper")).unwrap();
    fs::create_dir_all(right.join("shortcut/deeper")).unwrap();
    fs::create_dir_all(&left).unwrap();
    fs::write(external.join("deeper/secret"), b"must not list").unwrap();
    fs::write(right.join("shortcut/deeper/peer"), b"visible peer").unwrap();
    symlink(&external, left.join("shortcut")).unwrap();
    let entries = directory_entries_at(&left, &right, Path::new("shortcut/deeper")).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].relative_path,
        PathBuf::from("shortcut/deeper/peer")
    );
    assert!(entries[0].left.is_none());
    assert_eq!(
        entries[0].right.as_ref().unwrap().kind,
        DirectoryEntryKind::File
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn failed_replacement_and_restore_report_both_errors_and_keep_original() {
    let root = temp("failed-restore");
    let path = root.join("file.txt");
    let original = b"\xef\xbb\xbforiginal\r\n";
    fs::write(&path, original).unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");

    let error = save_working_file_with_rename(&mut file, |from, to| {
        if to == path {
            let message = if from.ends_with("original") {
                "restore blocked"
            } else {
                "replacement blocked"
            };
            return Err(std::io::Error::other(message));
        }
        fs::rename(from, to)
    })
    .unwrap_err();

    let backup = error.path.unwrap();
    assert!(backup.is_absolute() && backup.ends_with("original"));
    assert!(error.message.contains(&*backup.to_string_lossy()));
    assert!(error.message.contains(&*path.to_string_lossy()));
    assert!(error.message.contains("original was not restored"));
    assert!(error.message.contains("replacement blocked"));
    assert!(error.message.contains("restore blocked"));
    assert_eq!(fs::read(backup).unwrap(), original);
    assert!(!path.exists());
    assert!(file.is_dirty());
    assert_eq!(file.text(), "edited");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn post_move_fingerprint_failure_reports_unrestored_external_bytes() {
    let root = temp("changed-before-restore");
    let path = root.join("file.txt");
    fs::write(&path, b"baseline").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");

    let error = save_working_file_with_rename(&mut file, |from, to| {
        if from == path {
            fs::write(from, b"external edit")?;
            return fs::rename(from, to);
        }
        assert!(from.ends_with("original"));
        Err(std::io::Error::other("restore blocked"))
    })
    .unwrap_err();

    let backup = error.path.unwrap();
    assert!(error.message.contains(&*backup.to_string_lossy()));
    assert!(error.message.contains("file changed outside Versus"));
    assert!(error.message.contains("restore blocked"));
    assert_eq!(fs::read(backup).unwrap(), b"external edit");
    assert!(file.is_dirty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn successful_restore_returns_replacement_error_and_cleans_up() {
    let root = temp("successful-restore");
    let path = root.join("file.txt");
    fs::write(&path, b"original\r\n").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");

    let error = save_working_file_with_rename(&mut file, |from, to| {
        if from.extension() == Some(OsStr::new("tmp")) {
            return Err(std::io::Error::other("replacement blocked"));
        }
        fs::rename(from, to)
    })
    .unwrap_err();

    assert_eq!(error.path.as_ref(), Some(&path));
    assert_eq!(error.message, "replacement blocked");
    assert_eq!(fs::read(path).unwrap(), b"original\r\n");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert!(file.is_dirty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn post_move_validation_error_restores_the_moved_file() {
    let root = temp("restore-after-validation-error");
    let path = root.join("file.txt");
    fs::write(&path, b"baseline").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");

    let error = save_working_file_with_rename(&mut file, |from, to| {
        if from == path {
            fs::OpenOptions::new()
                .write(true)
                .open(from)?
                .set_len(DEFAULT_TEXT_SIZE_LIMIT + 1)?;
        }
        fs::rename(from, to)
    })
    .unwrap_err();

    assert_eq!(error.kind, CompareErrorKind::TooLarge);
    assert_eq!(
        fs::metadata(path).unwrap().len(),
        DEFAULT_TEXT_SIZE_LIMIT + 1
    );
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert!(file.is_dirty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn concurrent_creation_blocks_publication_and_preserves_both_writers() {
    use crate::core::replacement::rename_vacant;

    for existing in [false, true] {
        let root = temp(if existing {
            "reclaimed"
        } else {
            "newly-claimed"
        });
        let path = root.join("file.txt");
        if existing {
            fs::write(&path, b"original").unwrap();
        }
        let mut file = load_working_file(Some(&path)).unwrap();
        file.content.set_text("edited");
        let error = save_working_file_with_rename(&mut file, |from, to| {
            if from.extension() == Some(OsStr::new("tmp")) {
                fs::write(&path, b"another writer")?;
            }
            rename_vacant(from, to)
        })
        .unwrap_err();

        assert_eq!(fs::read(&path).unwrap(), b"another writer");
        assert!(file.is_dirty());
        let reported = error.path.unwrap();
        if existing {
            assert!(error.message.contains(&*reported.to_string_lossy()));
            assert_eq!(fs::read(reported).unwrap(), b"original");
        } else {
            assert_eq!(reported, path);
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn copies_permissions_from_the_entry_actually_moved() {
    use crate::core::replacement::rename_vacant;
    use std::os::unix::fs::PermissionsExt;

    let root = temp("moved-permissions");
    let path = root.join("file.txt");
    fs::write(&path, b"baseline").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");
    save_working_file_with_rename(&mut file, |from, to| {
        if from == path {
            fs::set_permissions(from, fs::Permissions::from_mode(0o700))?;
        }
        rename_vacant(from, to)
    })
    .unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(fs::read(&path).unwrap(), b"edited");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ambiguous_move_error_restores_an_original_already_moved() {
    use crate::core::replacement::rename_vacant;

    let root = temp("lost-move-reply");
    let path = root.join("file.txt");
    fs::write(&path, b"baseline").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");
    let error = save_working_file_with_rename(&mut file, |from, to| {
        rename_vacant(from, to)?;
        if from == path {
            return Err(std::io::Error::other("lost reply"));
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(error.message, "lost reply");
    assert_eq!(fs::read(&path).unwrap(), b"baseline");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert!(file.is_dirty());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn unsupported_exclusive_rename_uses_links_for_new_and_existing_files() {
    let root = temp("link-save");
    let path = root.join("output.tmp");
    for text in ["first", "second"] {
        let mut file = load_working_file(Some(&path)).unwrap();
        file.content.set_text(text);
        save_working_file_with_rename(&mut file, |_, _| {
            // EINVAL is returned by Linux mounts lacking RENAME_NOREPLACE.
            Err(std::io::Error::from_raw_os_error(22))
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert!(!file.is_dirty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn link_publication_and_rollback_preserve_a_competing_symlink() {
    let root = temp("link-race");
    let path = root.join("file");
    fs::write(&path, "original").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");
    let err = save_working_file_with_rename(&mut file, |from, _| {
        if from.ends_with("output.tmp") {
            // Points at the staged inode, but is a different directory entry.
            std::os::unix::fs::symlink(from, &path)?;
        }
        Err(ErrorKind::Unsupported.into())
    })
    .unwrap_err();
    assert!(err.message.contains("destination already exists"));
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    assert_eq!(fs::read(err.path.unwrap()).unwrap(), b"original");
    assert!(file.is_dirty());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn link_rollback_restores_the_swapped_symlink_itself() {
    let root = temp("link-restore-symlink");
    let path = root.join("file");
    let outside = root.join("other");
    fs::write(&outside, "original").unwrap();
    fs::write(&path, "original").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    file.content.set_text("edited");
    let err = save_working_file_with_rename(&mut file, |from, _| {
        if from == path {
            fs::remove_file(from)?;
            std::os::unix::fs::symlink(&outside, from)?;
        }
        Err(ErrorKind::Unsupported.into())
    })
    .unwrap_err();
    assert_eq!(err.kind, CompareErrorKind::InvalidPath);
    assert_eq!(fs::read_link(path).unwrap(), outside);
    assert_eq!(fs::read(outside).unwrap(), b"original");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn lost_publish_replies_accept_only_the_committed_entry() {
    use crate::core::replacement::rename_vacant;
    let root = temp("lost-publish");
    let path = root.join("file");
    for linked in [true, false] {
        let mut file = load_working_file(Some(&path)).unwrap();
        file.content
            .set_text(if linked { "linked" } else { "renamed" });
        save_working_file_with_rename(&mut file, |from, to| {
            if from.ends_with("output.tmp") && linked {
                // Simulate a committed LINK whose retransmission gets EEXIST.
                fs::hard_link(from, to)?;
                return Err(ErrorKind::Unsupported.into());
            }
            rename_vacant(from, to)?;
            if from.ends_with("output.tmp") {
                return Err(std::io::Error::other("lost rename reply"));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), file.text());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert!(!file.is_dirty());
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn redirecting_an_ancestor_during_publication_keeps_the_validated_identity() {
    use crate::core::replacement::rename_vacant;
    let root = temp("redirect-while-saving");
    let first = root.join("first");
    let second = root.join("second");
    let alias = root.join("alias");
    for parent in [&first, &second] {
        fs::create_dir_all(parent.join("sub")).unwrap();
    }
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    let file_path = Path::new("sub/file.txt");
    let path = alias.join(file_path);
    fs::write(&path, "original").unwrap();
    let mut file = load_working_file(Some(&path)).unwrap();
    let identity = file.identity.clone();
    file.content.set_text("edited");
    save_working_file_with_rename(&mut file, |from, to| {
        if from.ends_with("output.tmp") {
            fs::remove_file(&alias)?;
            std::os::unix::fs::symlink(&second, &alias)?;
        }
        rename_vacant(from, to)
    })
    .unwrap();
    assert_eq!(file.identity, identity);
    assert!(!file.is_dirty());
    assert_eq!(fs::read(first.join(file_path)).unwrap(), b"edited");
    assert!(!second.join(file_path).exists());
    fs::remove_dir_all(root).unwrap();
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn repeated_saves_follow_the_spelling_of_the_published_entry() {
    let root = temp("published-spelling");
    let original = root.join("Original.txt");
    let alias = root.join("original.txt");
    fs::write(&original, "original").unwrap();
    if !alias.exists() {
        // Case-sensitive volumes do not expose this alternate spelling.
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let mut file = load_working_file(Some(&alias)).unwrap();
    for text in ["first save", "second save"] {
        file.content.set_text(text);
        save_working_file(&mut file).unwrap();
        assert_eq!(file.identity, Some(fs::canonicalize(&alias).unwrap()));
        assert_eq!(fs::read_to_string(&alias).unwrap(), text);
        assert!(!file.is_dirty());
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn linux_syscall_and_filesystem_unsupported_errors_both_fall_back() {
    let root = temp("unsupported-linux");
    for errno in [38, 95] {
        // ENOSYS, EOPNOTSUPP
        let path = root.join(errno.to_string());
        fs::write(&path, "original").unwrap();
        let mut file = load_working_file(Some(&path)).unwrap();
        file.content.set_text("edited");
        save_working_file_with_rename(&mut file, |_, _| {
            Err(std::io::Error::from_raw_os_error(errno))
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"edited");
    }
    fs::remove_dir_all(root).unwrap();
}
