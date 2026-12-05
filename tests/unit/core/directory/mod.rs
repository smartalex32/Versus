use super::*;

#[test]
fn ascii_pairing_keeps_colliding_siblings_and_their_subtrees_separate() {
    let left = [
        "Docs",
        "Docs/Ab",
        "Docs/aB",
        "Docs/Ab/X",
        "Docs/aB/Y",
        "Docs/é",
        "Docs/ONLY",
    ]
    .map(PathBuf::from);
    let right = [
        "docs",
        "docs/Ab",
        "docs/AB",
        "docs/Ab/x",
        "docs/AB/y",
        "docs/É",
        "docs/only",
    ]
    .map(PathBuf::from);
    for (a, b) in [(&left, &right), (&right, &left)] {
        let paths = align_paths([a.iter(), b.iter()], &Default::default());
        let actual: BTreeSet<_> = paths
            .iter()
            .map(|(a, b)| (a.clone(), b.as_ref().unwrap_or(a).clone()))
            .collect();
        let expected = [
            ("Docs", "docs"),
            ("Docs/Ab", "docs/Ab"),
            ("Docs/AB", "docs/AB"),
            ("Docs/aB", "docs/aB"),
            ("Docs/Ab/X", "docs/Ab/x"),
            ("Docs/aB/Y", "docs/aB/Y"),
            ("Docs/AB/y", "docs/AB/y"),
            ("Docs/é", "docs/é"),
            ("Docs/É", "docs/É"),
            ("Docs/ONLY", "docs/only"),
        ]
        .map(|(l, r)| {
            if a == &left {
                (l.into(), r.into())
            } else {
                (r.into(), l.into())
            }
        });
        assert_eq!(actual, expected.into_iter().collect());
    }
}

#[test]
fn collision_on_either_side_requires_an_exact_match() {
    let names = ["Report", "REPORT"].map(PathBuf::from);
    let singleton = [PathBuf::from("report")];
    for (left, right) in [
        (names.as_slice(), singleton.as_slice()),
        (singleton.as_slice(), names.as_slice()),
    ] {
        let paths = align_paths([left.iter(), right.iter()], &Default::default());
        assert_eq!(paths.len(), 3);
        assert!(paths.values().all(Option::is_none));
    }
}
