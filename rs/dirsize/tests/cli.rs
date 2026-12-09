//! `dirsize` end to end: hand-computed fixtures, so the expected bytes and times are
//! written here, not derived from the walk.

use std::ffi::CString;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dirsize-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Set a modification time with `utimensat`, never following a symlink, so a link gets
/// its own time. No new crate: `libc` is already in the workspace lockfile.
fn set_mtime(path: &Path, epoch_seconds: i64) {
    let c = CString::new(path.as_os_str().as_bytes()).unwrap();
    let time = libc::timespec {
        tv_sec: epoch_seconds,
        tv_nsec: 0,
    };
    let times = [time, time];
    let rc = unsafe {
        libc::utimensat(
            libc::AT_FDCWD,
            c.as_ptr(),
            times.as_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    assert_eq!(
        rc,
        0,
        "utimensat {}: {}",
        path.display(),
        std::io::Error::last_os_error()
    );
}

fn write(path: &Path, bytes: usize, mtime: i64) {
    std::fs::write(path, vec![b'x'; bytes]).unwrap();
    set_mtime(path, mtime);
}

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dirsize"))
        .args(args)
        .output()
        .unwrap()
}

fn json(args: &[&str]) -> (Output, Value) {
    let out = run(args);
    let value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    (out, value)
}

#[test]
fn nested_fixture_matches_hand_computed_values() {
    let root = temp("nested");
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    write(&root.join("a.txt"), 5, 1_000_000_000);
    write(&root.join("sub/b.bin"), 7, 1_700_000_000);
    write(&root.join("sub/deep/c"), 3, 1_200_000_000);
    // Directory times outside the file range must not leak into either extreme.
    set_mtime(&root, 1_900_000_000);
    set_mtime(&root.join("sub"), 100_000_000);
    set_mtime(&root.join("sub/deep"), 100_000_000);

    let sub = root.join("sub");
    let (out, v) = json(&["--json", root.to_str().unwrap(), sub.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // 5 + 7 + 3 bytes; nested subtree 7 + 3.
    assert_eq!(v[0]["bytes"], 15);
    assert_eq!(v[0]["files"], 3);
    assert_eq!(v[0]["dirs"], 3);
    assert_eq!(v[0]["incomplete"], false);
    assert_eq!(v[0]["oldest_mtime"]["epoch_seconds"], 1_000_000_000);
    assert_eq!(v[0]["newest_mtime"]["epoch_seconds"], 1_700_000_000);
    assert_eq!(v[0]["newest_mtime"]["iso8601"], "2023-11-14T22:13:20Z");
    assert_eq!(v[0]["newest_mtime"]["nanoseconds"], 0);
    assert_eq!(v[1]["bytes"], 10);
    assert_eq!(v[1]["oldest_mtime"]["epoch_seconds"], 1_200_000_000);

    let text = run(&[root.to_str().unwrap()]);
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("15 bytes, newest 2023-11-14T22:13:20Z (epoch 1700000000)"),
        "{text}"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn symlinks_are_not_followed_and_a_loop_is_ordinary() {
    let root = temp("links");
    write(&root.join("f"), 10, 1_000_000_000);
    symlink("f", root.join("link")).unwrap(); // link size 1
    symlink(".", root.join("loop")).unwrap(); // link size 1, would hang if followed
    symlink("missing", root.join("broken")).unwrap(); // link size 7
    set_mtime(&root.join("link"), 1_700_000_000);
    set_mtime(&root.join("loop"), 1_100_000_000);
    set_mtime(&root.join("broken"), 1_200_000_000);

    let (out, v) = json(&["--json", root.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(v[0]["bytes"], 19); // 10 + 1 + 1 + 7, the target counted once
    assert_eq!(v[0]["files"], 1);
    assert_eq!(v[0]["symlinks"], 3);
    assert_eq!(v[0]["newest_mtime"]["epoch_seconds"], 1_700_000_000);
    assert_eq!(v[0]["oldest_mtime"]["epoch_seconds"], 1_000_000_000);

    // A requested symlink reports itself, not its target.
    let link = root.join("link");
    let (_, v) = json(&["--json", link.to_str().unwrap()]);
    assert_eq!(v[0]["bytes"], 1);
    assert_eq!(v[0]["symlinks"], 1);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn hard_links_count_once_and_sparse_files_count_apparent_size() {
    let root = temp("hard");
    std::fs::create_dir(root.join("sub")).unwrap();
    write(&root.join("orig"), 11, 1_300_000_000);
    std::fs::hard_link(root.join("orig"), root.join("sub/alias")).unwrap();
    write(&root.join("other"), 2, 1_400_000_000);
    let (_, v) = json(&["--json", root.to_str().unwrap()]);
    assert_eq!(v[0]["bytes"], 13);
    assert_eq!(v[0]["files"], 2);
    assert_eq!(v[0]["duplicate_hardlinks"], 1);
    assert_eq!(v[0]["oldest_mtime"]["epoch_seconds"], 1_300_000_000);

    let sparse = temp("sparse");
    let mut f = std::fs::File::create(sparse.join("hole")).unwrap();
    f.seek(SeekFrom::Start(1_048_575)).unwrap();
    f.write_all(b"x").unwrap();
    drop(f);
    set_mtime(&sparse.join("hole"), 1_300_000_000);
    let (_, v) = json(&["--json", sparse.to_str().unwrap()]);
    assert_eq!(v[0]["bytes"], 1_048_576);
    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_dir_all(&sparse).unwrap();
}

#[test]
fn empty_tree_missing_path_and_single_file() {
    let root = temp("empty");
    let (out, v) = json(&["--json", root.to_str().unwrap()]);
    assert!(out.status.success());
    assert_eq!(v[0]["bytes"], 0);
    assert_eq!(v[0]["dirs"], 1);
    assert!(v[0]["newest_mtime"].is_null());
    assert!(v[0]["oldest_mtime"].is_null());

    let missing = root.join("nope");
    let (out, v) = json(&["--json", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(v[0]["incomplete"], true);
    assert_eq!(v[0]["errors"][0]["path"], missing.to_str().unwrap());

    write(&root.join("one"), 4, 1_500_000_000);
    let one = root.join("one");
    let (_, v) = json(&["--json", one.to_str().unwrap()]);
    assert_eq!(v[0]["bytes"], 4);
    assert_eq!(v[0]["dirs"], 0);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn unreadable_directory_is_named_and_incomplete() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root reads it anyway; the missing-path test covers the row shape
    }
    let root = temp("unreadable");
    std::fs::create_dir(root.join("secret")).unwrap();
    write(&root.join("open"), 3, 1_300_000_000);
    write(&root.join("secret/hidden"), 100, 1_900_000_000);
    std::fs::set_permissions(root.join("secret"), std::fs::Permissions::from_mode(0o0)).unwrap();
    let (out, v) = json(&["--json", root.to_str().unwrap()]);
    std::fs::set_permissions(root.join("secret"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(v[0]["incomplete"], true);
    assert_eq!(v[0]["bytes"], 3); // a lower bound, never presented as clean
    assert_eq!(v[0]["dirs"], 2);
    assert_eq!(
        v[0]["errors"][0]["path"],
        root.join("secret").to_str().unwrap()
    );
    let text = run(&[root.to_str().unwrap()]);
    assert!(text.status.success()); // readable again after the restore above
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn thread_counts_give_identical_output() {
    let root = temp("threads");
    for d in 0..12 {
        let dir = root.join(format!("d{d:02}"));
        std::fs::create_dir(&dir).unwrap();
        for f in 0..4 {
            write(
                &dir.join(format!("f{f}")),
                d * 4 + f + 1,
                1_000_000_000 + (d * 4 + f) as i64 * 1_000_000,
            );
        }
    }
    // A multi-link file named in two directories, found by whichever workers get there.
    std::fs::hard_link(root.join("d00/f0"), root.join("d11/alias")).unwrap();
    symlink("../d00", root.join("d01/up")).unwrap();
    set_mtime(&root.join("d01/up"), 1_050_000_000);

    // Sum 1..=48 = 1176, alias adds nothing, link "../d00" adds 6.
    for threads in ["1", "4", "16"] {
        let (out, v) = json(&["--json", "--threads", threads, root.to_str().unwrap()]);
        assert!(out.status.success());
        assert_eq!(v[0]["bytes"], 1182, "threads {threads}");
        assert_eq!(v[0]["duplicate_hardlinks"], 1);
    }
    let one = run(&["--json", "--threads", "1", root.to_str().unwrap()]);
    let many = run(&["--json", "--threads", "4", root.to_str().unwrap()]);
    assert_eq!(one.stdout, many.stdout);
    assert_eq!(one.status.code(), many.status.code());
    std::fs::remove_dir_all(&root).unwrap();
}

/// A fifo, so an `others` child row is exercised as well as dirs, files and links.
fn fifo(path: &Path) {
    let c = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
}

#[test]
fn children_depth_one_and_two_rows_and_default_unchanged() {
    let root = temp("children");
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    std::fs::create_dir(root.join("empty")).unwrap();
    write(&root.join("a.txt"), 5, 1_000_000_000);
    write(&root.join("sub/b.bin"), 7, 1_700_000_000);
    write(&root.join("sub/deep/c"), 3, 1_200_000_000);
    symlink("sub", root.join("zlink")).unwrap(); // link size 3, never followed
    set_mtime(&root.join("zlink"), 1_100_000_000);
    fifo(&root.join("pipe"));
    let r = root.to_str().unwrap();

    // Default and --children 0 are the Slice 1 output byte for byte, no key at all.
    for args in [vec!["--json", r], vec!["--json", "--children", "0", r]] {
        let out = run(&args);
        assert!(out.status.success());
        assert!(!String::from_utf8(out.stdout)
            .unwrap()
            .contains("\"children\""));
    }
    assert_eq!(
        run(&["--json", r]).stdout,
        run(&["--json", "--children", "0", r]).stdout
    );
    assert_eq!(run(&[r]).stdout, run(&["--children", "0", r]).stdout);

    let (out, v) = json(&["--json", "--children", "1", r]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(v[0]["bytes"], 18); // 5 + 7 + 3 + 3, pipe adds nothing
    assert_eq!(v[0]["others"], 1);
    let kids = v[0]["children"].as_array().unwrap();
    let names: Vec<_> = kids.iter().map(|k| k["path"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["a.txt", "empty", "pipe", "sub", "zlink"]
            .map(|n| root.join(n).to_str().unwrap().to_owned())
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    assert_eq!(kids[0]["bytes"], 5);
    assert_eq!(kids[0]["files"], 1);
    assert_eq!(kids[0]["oldest_mtime"]["epoch_seconds"], 1_000_000_000);
    assert_eq!(kids[1]["bytes"], 0);
    assert_eq!(kids[1]["dirs"], 1);
    assert!(kids[1]["newest_mtime"].is_null());
    assert_eq!(kids[2]["others"], 1);
    assert_eq!(kids[3]["bytes"], 10);
    assert_eq!(kids[3]["dirs"], 2);
    assert_eq!(kids[3]["newest_mtime"]["epoch_seconds"], 1_700_000_000);
    assert_eq!(kids[3]["oldest_mtime"]["epoch_seconds"], 1_200_000_000);
    assert_eq!(kids[4]["bytes"], 3);
    assert_eq!(kids[4]["symlinks"], 1);
    assert_eq!(kids[4]["dirs"], 0);
    // Depth 1 is exhausted at the children: no row carries a `children` key, not
    // even the empty directory. Absence means "not expanded", never "empty".
    assert!(kids.iter().all(|k| k.get("children").is_none()));

    // Depth 2 expands the child directories; leaves and the depth limit stay bare.
    let (out, v) = json(&["--json", "--children", "2", "--threads", "1", r]);
    assert!(out.status.success());
    assert_eq!(v[0]["children"][1]["children"], serde_json::json!([])); // empty, expanded
    let sub = &v[0]["children"][3];
    assert_eq!(
        sub["children"][0]["path"],
        root.join("sub/b.bin").to_str().unwrap()
    );
    assert_eq!(sub["children"][0]["bytes"], 7);
    assert_eq!(
        sub["children"][1]["path"],
        root.join("sub/deep").to_str().unwrap()
    );
    assert_eq!(sub["children"][1]["bytes"], 3); // c, aggregated but not a row yet
    assert!(sub["children"][1].get("children").is_none());
    assert!(v[0]["children"][4].get("children").is_none()); // zlink is not a directory
                                                            // The thread count never changes child rows either.
    assert_eq!(
        run(&["--json", "--children", "2", "--threads", "1", r]).stdout,
        run(&["--json", "--children", "2", "--threads", "4", r]).stdout
    );

    // Text: parent first, then rows indented two spaces per level.
    let text = String::from_utf8(run(&["--children", "2", r]).stdout).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert!(lines[0].starts_with(&format!("{r}: 18 bytes")), "{text}");
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("  {r}/sub: 10 bytes"))),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("    {r}/sub/deep: 3 bytes"))),
        "{text}"
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn children_hardlinks_parent_is_authoritative() {
    let root = temp("children-hard");
    std::fs::create_dir(root.join("x")).unwrap();
    std::fs::create_dir(root.join("y")).unwrap();
    write(&root.join("x/orig"), 11, 1_300_000_000);
    std::fs::hard_link(root.join("x/orig"), root.join("x/again")).unwrap();
    std::fs::hard_link(root.join("x/orig"), root.join("y/alias")).unwrap();
    write(&root.join("y/other"), 2, 1_400_000_000);
    let (_, v) = json(&["--json", "--children", "1", root.to_str().unwrap()]);
    // One inode, three names: once in the parent, once per child that names it.
    assert_eq!(v[0]["bytes"], 13);
    assert_eq!(v[0]["files"], 2);
    assert_eq!(v[0]["duplicate_hardlinks"], 2);
    let kids = v[0]["children"].as_array().unwrap();
    assert_eq!(kids[0]["bytes"], 11); // x, deduplicated within itself
    assert_eq!(kids[0]["duplicate_hardlinks"], 1);
    assert_eq!(kids[1]["bytes"], 13); // y: alias 11 + other 2
    assert_eq!(kids[1]["duplicate_hardlinks"], 0);
    // Child rows deliberately sum to more than the authoritative parent.
    assert_eq!(
        kids[0]["bytes"].as_u64().unwrap() + kids[1]["bytes"].as_u64().unwrap(),
        24
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn children_unreadable_empty_file_and_missing_shapes() {
    let root = temp("children-shapes");
    std::fs::create_dir(root.join("empty")).unwrap();
    write(&root.join("one"), 4, 1_500_000_000);
    let missing = root.join("nope");
    let (out, v) = json(&[
        "--json",
        "--children",
        "1",
        root.join("empty").to_str().unwrap(),
        root.join("one").to_str().unwrap(),
        missing.to_str().unwrap(),
    ]);
    assert_eq!(out.status.code(), Some(1)); // the missing path
    assert_eq!(v[0]["children"], serde_json::json!([]));
    assert!(v[1].get("children").is_none());
    assert_eq!(v[2]["incomplete"], true);
    assert!(v[2].get("children").is_none());
    // Hidden entries are children like any others.
    write(&root.join(".hidden"), 1, 1_500_000_000);
    let (_, v) = json(&["--json", "--children", "1", root.to_str().unwrap()]);
    assert_eq!(
        v[0]["children"][0]["path"],
        root.join(".hidden").to_str().unwrap()
    );
    assert_eq!(v[0]["children"][0]["bytes"], 1);
    std::fs::remove_dir_all(&root).unwrap();

    if unsafe { libc::geteuid() } == 0 {
        return; // root reads it anyway
    }
    let root = temp("children-unreadable");
    std::fs::create_dir(root.join("secret")).unwrap();
    write(&root.join("open"), 3, 1_300_000_000);
    write(&root.join("secret/hidden"), 100, 1_900_000_000);
    std::fs::set_permissions(root.join("secret"), std::fs::Permissions::from_mode(0o0)).unwrap();
    let (out, v) = json(&["--json", "--children", "2", root.to_str().unwrap()]);
    std::fs::set_permissions(root.join("secret"), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(v[0]["incomplete"], true);
    assert_eq!(v[0]["bytes"], 3);
    assert_eq!(v[0]["errors"].as_array().unwrap().len(), 1);
    let secret = &v[0]["children"][1];
    assert_eq!(secret["path"], root.join("secret").to_str().unwrap());
    assert_eq!(secret["incomplete"], true);
    assert_eq!(secret["bytes"], 0); // a lower bound, with the error named once
    assert_eq!(secret["dirs"], 1);
    assert_eq!(secret["errors"].as_array().unwrap().len(), 1);
    assert_eq!(
        secret["errors"][0]["path"],
        root.join("secret").to_str().unwrap()
    );
    assert_eq!(secret["children"], serde_json::json!([]));
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn help_guides_and_usage_errors() {
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["quickstart"],
        vec!["userguide"],
    ] {
        let out = run(&args);
        assert!(out.status.success(), "{args:?}");
        assert!(!out.stdout.is_empty(), "{args:?}");
    }
    let guide = String::from_utf8(run(&["userguide"]).stdout).unwrap();
    assert!(guide.contains("Hard links count once"), "{guide}");
    assert!(guide.contains("--children 1"), "{guide}");
    assert_eq!(run(&[]).status.code(), Some(2));
    let root = temp("usage");
    assert_eq!(
        run(&["--threads", "0", root.to_str().unwrap()])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&["--threads", "257", root.to_str().unwrap()])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run(&["--children", "17", root.to_str().unwrap()])
            .status
            .code(),
        Some(2)
    );
    assert!(run(&["--children", "16", root.to_str().unwrap()])
        .status
        .success());
    std::fs::remove_dir_all(&root).unwrap();
}
