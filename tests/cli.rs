use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_versus"))
        .args(args)
        .output()
        .expect("Versus CLI should launch")
}

#[test]
fn help_and_version_exit_successfully_without_opening_a_window() {
    let help = run(&["--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("Usage: versus"));
    assert!(help.contains("--diff"));
    assert!(help.contains("--folder"));
    assert!(help.contains("read-only"));

    let version = run(&["--version"]);
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        concat!("Versus ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn malformed_arguments_exit_with_usage_error_without_opening_a_window() {
    for args in [
        vec!["--diff", "only-one-file"],
        vec!["left", "right", "extra"],
        vec!["--unknown"],
        vec!["--diff", "--folder", "left", "right"],
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("Versus:"));
        assert!(error.contains("Usage: versus"));
        assert!(output.stdout.is_empty());
    }
}

fn sandbox(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "versus-cli-{name}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn three_way_merge_combines_disjoint_changes_and_writes_no_markers() {
    let root = sandbox("disjoint");
    let base = root.join("base.txt");
    let ours = root.join("ours.txt");
    let theirs = root.join("theirs.txt");
    let output = root.join("output.txt");
    fs::write(&base, "one\ntwo\nthree\n").unwrap();
    fs::write(&ours, "one\nOURS\nthree\n").unwrap();
    fs::write(&theirs, "one\ntwo\nTHEIRS\n").unwrap();

    let result = run(&[
        "--merge",
        base.to_str().unwrap(),
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(&output).unwrap(), "one\nOURS\nTHEIRS\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn three_way_merge_accepts_mixed_utf16_and_utf8_inputs() {
    let root = sandbox("utf16");
    let base = root.join("base");
    let ours = root.join("ours");
    let theirs = root.join("theirs");
    let out = root.join("out");
    fs::write(&base, "\u{feff}old\r\n").unwrap();
    let le: Vec<_> = "\u{feff}雪\r\n"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let be: Vec<_> = "\u{feff}old\n"
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    fs::write(&ours, &le).unwrap();
    fs::write(&theirs, be).unwrap();
    let result = run(&[
        "--merge",
        base.to_str().unwrap(),
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--output",
        out.to_str().unwrap(),
    ]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read(&out).unwrap(), le);
    fs::remove_dir_all(root).unwrap();
}

fn assert_merge_bytes(base: &[u8], ours: &[u8], theirs: &[u8], code: i32, expected: &[u8]) {
    let root = sandbox(std::thread::current().name().unwrap_or("format"));
    for (name, bytes) in [("base", base), ("ours", ours), ("theirs", theirs)] {
        fs::write(root.join(name), bytes).unwrap();
    }
    let result = Command::new(env!("CARGO_BIN_EXE_versus"))
        .current_dir(&root)
        .args(["--merge", "base", "ours", "theirs", "--output", "out"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(code), "{result:?}");
    assert_eq!(fs::read(root.join("out")).unwrap(), expected);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn clean_merge_preserves_crlf_when_all_three_inputs_use_it() {
    assert_merge_bytes(
        b"one\r\ntwo\r\nthree\r\n",
        b"one\r\nOURS\r\nthree\r\n",
        b"one\r\ntwo\r\nTHEIRS\r\n",
        0,
        b"one\r\nOURS\r\nTHEIRS\r\n",
    );
}

#[test]
fn merge_uses_dominant_ending_then_first_observed_on_ties() {
    for (ours, expected) in [
        ("a\nb\r\nc\r\nd", "a\r\nb\r\nc\r\nchanged"),
        ("a\rb\nc\r\nd", "a\rb\rc\rchanged"),
        ("a\r\nb\rc\nd", "a\r\nb\r\nc\r\nchanged"),
    ] {
        assert_merge_bytes(
            b"a\nb\nc\nd",
            ours.as_bytes(),
            b"a\nb\nc\nchanged",
            0,
            expected.as_bytes(),
        );
    }
    assert_merge_bytes(b"one", b"one", b"one\r\ntwo\r\n", 0, b"one\ntwo\n");
}

#[test]
fn conflict_markers_follow_ours_encoding_and_endings() {
    let ours = "\u{feff}雪\r\n";
    let expected = "\u{feff}<<<<<<< OURS\r\n雪\r\n=======\r\nright\r\n>>>>>>> THEIRS\r\n";
    assert_merge_bytes(
        b"old\n",
        ours.as_bytes(),
        b"right\n",
        1,
        expected.as_bytes(),
    );
    let be = |s: &str| {
        s.encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>()
    };
    assert_merge_bytes(b"old\n", &be(ours), b"right\n", 1, &be(expected));
}

#[test]
fn merge_preserves_content_bom_following_encoding_signature() {
    let ours = "\u{feff}\u{feff}new";
    assert_merge_bytes(b"old", ours.as_bytes(), b"old", 0, ours.as_bytes());
}

#[test]
fn three_way_merge_keeps_identical_edits_and_reports_conflicts() {
    let root = sandbox("conflicts");
    let base = root.join("base.txt");
    let ours = root.join("ours.txt");
    let theirs = root.join("theirs.txt");
    let output = root.join("output.txt");
    fs::write(&base, "same\nchange\n").unwrap();
    fs::write(&ours, "same\nOURS\n").unwrap();
    fs::write(&theirs, "same\nTHEIRS\n").unwrap();

    let result = run(&[
        "--merge",
        base.to_str().unwrap(),
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ]);
    assert_eq!(result.status.code(), Some(1));
    assert!(
        String::from_utf8(result.stderr)
            .unwrap()
            .contains("conflicts")
    );
    assert_eq!(
        fs::read_to_string(&output).unwrap(),
        "same\n<<<<<<< OURS\nOURS\n=======\nTHEIRS\n>>>>>>> THEIRS\n"
    );

    let identical = root.join("identical.txt");
    fs::write(&ours, "same\nCHANGED\n").unwrap();
    fs::write(&theirs, "same\nCHANGED\n").unwrap();
    let result = run(&[
        "--merge",
        base.to_str().unwrap(),
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--output",
        identical.to_str().unwrap(),
    ]);
    assert!(result.status.success());
    assert_eq!(fs::read_to_string(identical).unwrap(), "same\nCHANGED\n");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn three_way_merge_rejects_a_directory_spelling_as_output() {
    let root = sandbox("output-directory-spelling");
    fs::write(root.join("input"), "merged\n").unwrap();
    for output in ["output/", "output/."] {
        let result = Command::new(env!("CARGO_BIN_EXE_versus"))
            .current_dir(&root)
            .args(["--merge", "input", "input", "input", "--output", output])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(!root.join("output").exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn three_way_merge_refuses_to_replace_output_without_overwrite() {
    let root = sandbox("overwrite");
    let base = root.join("base.txt");
    let ours = root.join("ours.txt");
    let theirs = root.join("theirs.txt");
    let output = root.join("output.txt");
    fs::write(&base, "a\n").unwrap();
    fs::write(&ours, "b\n").unwrap();
    fs::write(&theirs, "b\n").unwrap();
    fs::write(&output, "keep\n").unwrap();

    let args = [
        "--merge",
        base.to_str().unwrap(),
        ours.to_str().unwrap(),
        theirs.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ];
    let refused = run(&args);
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(fs::read_to_string(&output).unwrap(), "keep\n");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&output, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut overwrite_args = args.to_vec();
    overwrite_args.push("--overwrite");
    let saved = run(&overwrite_args);
    assert!(saved.status.success());
    assert_eq!(fs::read_to_string(&output).unwrap(), "b\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o7777,
            0o755
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[test]
fn three_way_merge_refuses_live_and_dangling_output_symlinks() {
    use std::os::unix::fs::symlink;

    let root = sandbox("output-symlink");
    let input = root.join("input");
    let output = root.join("output");
    let target = root.join("target");
    fs::write(&input, "merged\n").unwrap();
    symlink(&target, &output).unwrap();

    for target_exists in [false, true] {
        if target_exists {
            fs::write(&target, "keep\n").unwrap();
        }
        let input = input.to_str().unwrap();
        let args = [
            "--merge",
            input,
            input,
            input,
            "--output",
            output.to_str().unwrap(),
        ];
        for overwrite in [false, true] {
            let mut args = args.to_vec();
            if overwrite {
                args.push("--overwrite");
            }
            let result = run(&args);
            assert_eq!(result.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&result.stderr).contains("symlink"));
            assert_eq!(fs::read_link(&output).unwrap(), target);
            if target_exists {
                assert_eq!(fs::read_to_string(&target).unwrap(), "keep\n");
            } else {
                assert!(!target.exists());
            }
        }
    }
    fs::remove_dir_all(root).unwrap();
}
