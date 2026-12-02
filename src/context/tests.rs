use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

const LIMIT: usize = 1_000_000;

fn snapshot(display_path: &str, content: &[u8]) -> FileSnapshot {
    FileSnapshot {
        display_path: display_path.to_owned(),
        resolved: Path::new("/srv").join(display_path),
        content: content.to_vec(),
    }
}

fn packed(files: &[FileSnapshot]) -> String {
    String::from_utf8(pack_files_unbounded(files)).unwrap()
}

fn write_file(path: &Path, content: &[u8]) {
    fs::write(path, content).unwrap();
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

#[test]
fn a_pattern_with_many_stars_does_not_retry_the_earlier_ones() {
    // Retrying every earlier star would take more steps than could ever finish: the number of
    // ways to place 40 marks in a name of 255 letters.
    let name = [b'a'; 255];
    let mut pattern = b"*a".repeat(40);
    pattern.push(b'b');
    assert!(!fnmatch_period(&pattern, &name));
    pattern.pop();
    assert!(fnmatch_period(&pattern, &name));
    assert!(fnmatch_period(b"*a*[b-d]*?e", b"xaxxcxxxe"));
    assert!(!fnmatch_period(b"*a*[b-d]*?e", b"xaxxce"));
}

#[test]
fn a_caret_in_a_bracket_is_an_ordinary_member_under_posixly_correct() {
    // Expected values from glibc fnmatch(3) with POSIXLY_CORRECT set.
    let posix = |name: &[u8]| {
        Matcher {
            pattern: b"[^a].txt",
            caret_negates: false,
        }
        .matches(0, name, true)
            == Outcome::Match
    };
    assert!(posix(b"a.txt"));
    assert!(!posix(b"b.txt"));
    assert!(posix(b"^.txt"));
    assert!(!fnmatch_period(b"[^a].txt", b"a.txt"));
    assert!(fnmatch_period(b"[^a].txt", b"b.txt"));
    assert!(fnmatch_period(b"[^a].txt", b"^.txt"));
}

#[test]
fn fnmatch_agrees_with_the_c_library() {
    // Expected values from glibc fnmatch(3) with FNM_PERIOD in the "C" locale.
    let cases: &[(&[u8], &[u8], bool)] = &[
        (b"*", b"", true),
        (b"*", b"abc", true),
        (b"*", b".hidden", false),
        (b".*", b".hidden", true),
        (b"*.cpp", b"a.cpp", true),
        (b"*.cpp", b".a.cpp", false),
        (b"*.cpp", b"a.cp", false),
        (b"a*b*c", b"aXbYc", true),
        (b"a*b*c", b"abcb", false),
        (b"**", b"x", true),
        (b"*a", b"a", true),
        (b"a*", b"a", true),
        (b"*?", b"", false),
        (b"*?", b"x", true),
        (b"*??", b"x", false),
        (b"?*", b".x", false),
        (b"*.*", b"a.b", true),
        (b"a.*", b"a.b", true),
        (b"?", b"a", true),
        (b"?", b"", false),
        (b"?", b"ab", false),
        (b"?", b".", false),
        (b"??", b".a", false),
        (b"a?", b"a.", true),
        (b"test?.cpp", b"test1.cpp", true),
        (b"test?.cpp", b"test.cpp", false),
        (b"[abc]", b"b", true),
        (b"[abc]", b"d", false),
        (b"[a-c]", b"b", true),
        (b"[a-c]", b"d", false),
        (b"[c-a]", b"b", false),
        (b"[a-a]", b"a", true),
        (b"[0-9]", b"5", true),
        (b"[0-9]", b"a", false),
        (b"[!a]", b"b", true),
        (b"[!a]", b"a", false),
        (b"[^a]", b"b", true),
        (b"[^a]", b"a", false),
        (b"[!a-c]", b"d", true),
        (b"[!a-c]", b"b", false),
        (b"[]]", b"]", true),
        (b"[]a]", b"a", true),
        (b"[!]]", b"]", false),
        (b"[!]]", b"a", true),
        (b"[a-]", b"-", true),
        (b"[-a]", b"-", true),
        (b"[a-]", b"b", false),
        (b"[]-a]", b"_", true),
        (b"[%--]", b",", true),
        (b"[.]", b".", false),
        (b"[.]x", b".x", false),
        (b"[!a]x", b".x", false),
        (b"x[.]", b"x.", true),
        (b"[[]", b"[", true),
        (b"[\\]]", b"]", true),
        (b"[\\a]", b"a", true),
        (b"[\\]", b"]", false),
        (b"[a\\-c]", b"-", true),
        (b"[a\\-c]", b"b", false),
        (b"[a-\\c]", b"b", true),
        (b"[\\a-c]", b"b", true),
        (b"[[:alpha:]]", b"q", true),
        (b"[[:alpha:]]", b"1", false),
        (b"[[:digit:]]", b"7", true),
        (b"[[:digit:]]", b"x", false),
        (b"[[:alnum:]]", b"_", false),
        (b"[[:alnum:]]", b"Z", true),
        (b"[[:upper:]]", b"Q", true),
        (b"[[:upper:]]", b"q", false),
        (b"[[:lower:]]", b"q", true),
        (b"[[:space:]]", b"\t", true),
        (b"[[:space:]]", b"\x0b", true),
        (b"[[:space:]]", b"x", false),
        (b"[[:blank:]]", b" ", true),
        (b"[[:blank:]]", b"\n", false),
        (b"[[:punct:]]", b"!", true),
        (b"[[:punct:]]", b"a", false),
        (b"[[:xdigit:]]", b"F", true),
        (b"[[:xdigit:]]", b"g", false),
        (b"[[:cntrl:]]", b"\x01", true),
        (b"[[:cntrl:]]", b"\x7f", true),
        (b"[[:graph:]]", b" ", false),
        (b"[[:graph:]]", b"~", true),
        (b"[[:print:]]", b" ", true),
        (b"[[:print:]]", b"\x7f", false),
        (b"[[:alpha:]]", b"\xe9", false),
        (b"[[:print:]]", b"\xa0", false),
        (b"[![:alpha:]]", b"\xe9", true),
        (b"[[:alpha:][:digit:]]", b"5", true),
        (b"[[:alpha:]-]", b"-", true),
        (b"[[:bogus:]]", b"a", false),
        (b"[a[:bogus:]]", b"a", true),
        (b"[b[:bogus:]]", b"a", false),
        (b"[[::]]", b"a", false),
        (b"[[:alpha]", b"a", true),
        (b"[[:alpha]", b"[", true),
        (b"[[:]", b":", true),
        (b"[[:Alpha:]]", b"A", false),
        (b"[[:zz:]]", b"z", false),
        (b"[[=a=]]", b"a", true),
        (b"[[=a=]]", b"b", false),
        (b"[[=a=]b]", b"b", true),
        (b"[[==]]", b"=", false),
        (b"[[=ab=]]", b"a", false),
        (b"[a[=b]", b"a", false),
        (b"[a[=b]", b"[a", false),
        (b"[[.a.]]", b"a", true),
        (b"[[.a.]]", b"b", false),
        (b"[[.-.]a]", b"-", true),
        (b"[[.a.]-c]", b"b", true),
        (b"[a-[.c.]]", b"b", true),
        (b"[[.ab.]]", b"a", false),
        (b"[[.a.]-]", b"a", false),
        (b"[[.a", b"[[.a", false),
        (b"[[.", b"a", false),
        (b"[", b"[", true),
        (b"[", b"a", false),
        (b"[a", b"[a", true),
        (b"[a", b"a", false),
        (b"[ab", b"[ab", true),
        (b"a[", b"a[", true),
        (b"[]", b"[]", true),
        (b"[!", b"[!", true),
        (b"[a-", b"a", false),
        (b"[a-", b"[a-", false),
        (b"*[", b"x[", true),
        (b"[[", b"[[", true),
        (b"[c[", b"[c[", true),
        (b"\\", b"", false),
        (b"\\", b"\\", false),
        (b"a\\", b"a", false),
        (b"a\\", b"a\\", false),
        (b"\\*", b"*", true),
        (b"\\*", b"a", false),
        (b"\\?", b"?", true),
        (b"\\[a]", b"[a]", true),
        (b"\\a", b"a", true),
        (b"\\\\", b"\\", true),
        (b"*\\*", b"x*", true),
        (b"*\\", b"x", false),
        (b"[\\", b"[", false),
        (b"[a\\", b"a", false),
        (b"\\.x", b".x", true),
        (b".x", b".x", true),
        (b"*x", b".x", false),
        (b".?", b"..", true),
        (b"*", b".", false),
        (b"*", b"..", false),
        (b"[.]*", b".git", false),
        (b"?git", b".git", false),
        (b"\x80", b"\x80", true),
        (b"[\x80-\xff]", b"\xc3", true),
        (b"[\x80-\xff]", b"a", false),
        (b"?", b"\xff", true),
        (b"*\xa9", b"caf\xc3\xa9", true),
        (b"caf?", b"caf\xc3\xa9", false),
        (b"caf??", b"caf\xc3\xa9", true),
        (b"[^\x80]", b"\x81", true),
        (b"a b", b"a b", true),
        (b"*.c?p", b"main.cpp", true),
        (b"*.[ch]", b"x.h", true),
        (b"*.[ch]", b"x.o", false),
        (b"[A-Z]*", b"Readme", true),
        (b"[A-Z]*", b"readme", false),
        (b"*[0-9]", b"file10", true),
        (b"*[!0-9]", b"file10", false),
        (b"*?[!.]", b"a.", false),
        (b"*?[.]", b"a.", false),
        (b"?*[.]", b".a.", false),
        (b"[=[-\x7f] ", b"= ", true),
        (b"[[:upper:]-]\t", b"-\t", true),
        (b"\\?[ -A\x7f-][^] - ]*", b"?-:", true),
        (b"*-\\[*\x01b[\\\x7f*\\*]", b"-[\x01b*", true),
        (b"*\x80=*", b"\x80=", true),
        (b"[] -A[:upper:]a]", b"*", true),
        (b"?\\??", b"!?\x01", true),
        (b"[![:cntrl:]\xff-?]", b"]", true),
        (b"*1A\\\xff[!\\[]*!", b"1A\xff\xff!", true),
        (b"\\[[.[:space:]]", b"[.", true),
        (b"b*\tc*\\?", b"b\tc?", true),
        (b"[ -[?][- ]!*c", b"? !c", true),
        (b"?\\:[!-\x7f\\\x80[.1.]]", b"c:\xff", true),
        (b"[[-\x80A]", b"A", true),
        (b"\\A?", b"AA", true),
        (b"[^1[.*.].]", b"\x01", true),
        (b"?-\\[\\z\\?", b"A-[z?", true),
        (b"??", b"]^", true),
        (b".\\?=", b".?=", true),
        (b"\\][!][.c.]][.]\x7f?", b"]?.\x7f\\", true),
        (b".\\:[*]][\x80[:print:][:lower:]]", b".:*]*", true),
        (b"\\1:]*", b"1:]", true),
        (b"*:^?", b":^=", true),
        (b"z[c!-\xff[:print:]][[=.=] [:cntrl:]]*", b"zc ", true),
        (b"\tA=??", b"\tA=zb", true),
        (b"\\.*\x80\\[[^][:lower:]]?", b".\x80[?\t", true),
        (b"\\[A?", b"[A?", true),
        (b"[z[.\x80.][:cntrl:]]*", b"z", true),
        (b"[\x01[=?=]\x01]", b"\x01", true),
        (b"A\x7f", b"A\x7f", true),
        (b"[\xff-.!]:^ ", b".!]:^ ", false),
        (b"[[.!.]-z\\!.]\\\x80[*-\\\x01\x01]", b".\x80\x01", false),
        (b"[*-\x80][]-][][...][:digit:]]", b"=?1", false),
        (b"\\.[]-b[=\\=][. .]]", b".=", false),
        (b"[\xff- [:graph:] -:][[:punct:]\\?z-?].", b"\x80].", false),
        (b"*.[!]\t!- \\*][^-- ]*a[^-[.\x7f.]", b".\t a1", false),
        (b"[!]\xff[.*.]-z][A]?\\1", b"\xff!a1", false),
        (b"[[...]][!.[::][.\x80.]-z]", b"..", false),
        (b"[!*-\\[.\x80.]-z", b"\x80", false),
        (b"[z]-\x7f]?[[.z.]-z[.c.]z][][]?\\", b"z\tz[A", false),
        (b"[[=b=] ?*", b" ^", false),
        (
            b"[\x01]-\x01\xff][!a]b[^[.\x7f.]-][a-^[=\x80=]",
            b"\x01ab=-",
            false,
        ),
        (b".?b[]]\\", b".*b]", false),
        (b"[[.A.]-z ][\xff\\:--\x7f]*1", b"z\xffa", false),
        (b"[::-][!c].[[:punct:]]*", b":A.\xff", false),
        (b"[[.z.]-z1-c[:bogus:]]:\x01^", b"!:\x01^", false),
        (b"[-.[:upper:]]\\-", b".-", false),
        (b"[[= =]:-=]", b".", false),
        (b"[.:-\xff\\A!?*\x80", b".!-\x80", false),
        (b"[!.?-z.\\z\xff=\\*[][:bogus:]\\=]", b".z\xff=*.", false),
        (b"[][::]]]*\\", b"]", false),
        (b"[]\x01][^[=]=][:space:].]?*", b":*c", false),
        (b"\\[[[:alpha:]=-]", b"[.", false),
        (b"\\.??[\xff[][ -\t[:xdigit:][.?.]]", b"..\x01[]", false),
        (b"[--z]=[^[:upper:][:print:][.1.]]:\x7f", b".==:\x7f", false),
        (b"[!*][!1-]][!\xff-b*\\", b"*A\x7fb", false),
        (b"[![=z=]A[::]]*", b"A", false),
        (b"[.[]", b".", false),
        (b".[!:-^ ][?]-[^-\\c\\]", b". ?-a", false),
        (b"[[:blank:]\x80-\x01]\\*[^[=\x01=] ]", b"z* ", false),
    ];
    for &(pattern, name, expected) in cases {
        assert_eq!(
            fnmatch_period(pattern, name),
            expected,
            "pattern {:?} name {:?}",
            String::from_utf8_lossy(pattern),
            String::from_utf8_lossy(name)
        );
    }
}

#[test]
fn fence_for_is_longer_than_any_backtick_run() {
    assert_eq!(fence_for("plain text"), "```");
    assert_eq!(fence_for("inline `code` and ``more``"), "```");
    assert_eq!(fence_for("a ``` b"), "````");
    assert_eq!(fence_for("x ```` y ``"), "`````");
}

#[test]
fn pack_files_right_aligns_line_numbers_to_the_widest_number() {
    let content: String = (1..=10).map(|line| format!("line {line}\n")).collect();
    assert_eq!(
        packed(&[snapshot("notes.txt", content.as_bytes())]),
        "File: notes.txt\n```\n 1 | line 1\n 2 | line 2\n 3 | line 3\n 4 | line 4\n 5 | line 5\n \
         6 | line 6\n 7 | line 7\n 8 | line 8\n 9 | line 9\n10 | line 10\n```\n"
    );
}

#[test]
fn pack_files_handles_empty_files_and_a_missing_final_newline() {
    assert_eq!(
        packed(&[snapshot("empty.txt", b"")]),
        "File: empty.txt\n```\n```\n"
    );
    assert_eq!(
        packed(&[snapshot("f.txt", b"a\nb")]),
        "File: f.txt\n```\n1 | a\n2 | b\n```\n"
    );
    assert_eq!(
        packed(&[snapshot("blank.txt", b"\n\n")]),
        "File: blank.txt\n```\n1 | \n2 | \n```\n"
    );
}

#[test]
fn pack_files_grows_the_fence_and_separates_files_with_a_blank_line() {
    assert_eq!(
        packed(&[snapshot("a.md", b"````\n"), snapshot("b.txt", b"x\n")]),
        "File: a.md\n`````\n1 | ````\n`````\n\nFile: b.txt\n```\n1 | x\n```\n"
    );
}

#[test]
fn pack_files_keeps_bytes_that_are_not_utf8_and_counts_them_exactly() {
    let files = [snapshot("latin1.txt", b"caf\xe9\r\nna\xefve")];
    let expected = b"File: latin1.txt\n```\n1 | caf\xe9\r\n2 | na\xefve\n```\n".to_vec();
    assert_eq!(pack_files_unbounded(&files), expected);
    assert_eq!(pack_files(&files, expected.len()).unwrap(), expected);
    assert!(pack_files(&files, expected.len() - 1).is_err());
}

#[test]
fn file_patterns_preserve_order_duplicates_and_explicit_directory_levels() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    fs::create_dir_all(path("tests/unit/deeper")).unwrap();
    fs::create_dir(path("tests/fake.cpp")).unwrap();
    symlink(path("tests/unit"), path("tests/link.cpp")).unwrap();
    for name in [
        "tests/z.cpp",
        "tests/a b.cpp",
        "tests/.hidden.cpp",
        "tests/unit/test1.cpp",
        "tests/unit/deeper/test2.cpp",
    ] {
        write_file(&path(name), b"text");
    }
    let arguments: Vec<String> = [
        "tests/z.cpp",
        "tests/*.cpp",
        "tests/unit/test[0-9].cp?",
        "tests/*/test?.cpp",
        "tests/.*.cpp",
    ]
    .iter()
    .map(|name| text(&path(name)))
    .collect();
    let expected: Vec<PathBuf> = [
        "tests/z.cpp",
        "tests/a b.cpp",
        "tests/z.cpp",
        "tests/unit/test1.cpp",
        "tests/link.cpp/test1.cpp",
        "tests/unit/test1.cpp",
        "tests/.hidden.cpp",
    ]
    .iter()
    .map(|name| path(name))
    .collect();
    assert_eq!(expand_file_arguments(&arguments).unwrap(), expected);
}

#[test]
fn file_patterns_match_existing_literal_suffixes_and_report_directory_scan_failures() {
    let dir = tempfile::tempdir().unwrap();
    let readable = dir.path().join("readable");
    let private_dir = dir.path().join("private");
    fs::create_dir(&private_dir).unwrap();
    fs::create_dir(&readable).unwrap();
    write_file(&readable.join("notes.txt"), b"text");
    write_file(&dir.path().join("regular"), b"not a directory");
    write_file(
        &dir.path().join("*"),
        b"literal wildcard, also not a directory",
    );
    let result = expand_file_arguments(&[text(&dir.path().join("*/notes.txt"))]).unwrap();
    assert_eq!(result, [readable.join("notes.txt")]);
    fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let probe = fs::read_dir(&private_dir);
    let selection = expand_file_arguments(&[text(&dir.path().join("*/*.txt"))]);
    fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o700)).unwrap();
    if probe.is_err_and(|error| error.kind() == ErrorKind::PermissionDenied) {
        let error = selection.unwrap_err();
        assert_eq!(error.code, Exit::Usage);
        assert!(
            error.message.contains(&text(&private_dir)),
            "{}",
            error.message
        );
    } else {
        assert_eq!(selection.unwrap(), result);
    }
}

#[test]
fn file_patterns_prefer_literal_names_including_dangling_symlinks() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["a[1]", "a1", "b1"] {
        write_file(&dir.path().join(name), b"x");
    }
    symlink(dir.path().join("absent"), dir.path().join("b[1]")).unwrap();
    let literals = [
        text(&dir.path().join("a[1]")),
        text(&dir.path().join("b[1]")),
        text(dir.path()),
    ];
    let expected: Vec<PathBuf> = literals.iter().map(PathBuf::from).collect();
    assert_eq!(expand_file_arguments(&literals).unwrap(), expected);
    assert!(read_snapshot(Path::new(&literals[1]), LIMIT).is_err());
}

#[test]
fn file_patterns_selecting_only_directories_or_nothing_report_usage_errors() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("one")).unwrap();
    for pattern in ["*", "*.missing", "*/"] {
        let error = expand_file_arguments(&[text(&dir.path().join(pattern))]).unwrap_err();
        assert_eq!(error.code, Exit::Usage);
        assert!(
            error.message.contains("no files match"),
            "{}",
            error.message
        );
    }
}

#[test]
fn file_patterns_keep_the_spelling_of_relative_and_doubled_separators() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    write_file(&dir.path().join("sub/a.txt"), b"a");
    let doubled = format!("{}//sub/./*.txt", text(dir.path()));
    let expected = format!("{}/sub/./a.txt", text(dir.path()));
    assert_eq!(
        expand_file_arguments(&[doubled]).unwrap(),
        [PathBuf::from(expected)]
    );
    assert_eq!(relative_pieces(b"a//b/"), [&b"a"[..], b"b", b""]);
}

#[test]
fn read_snapshot_keeps_the_display_path_as_given() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    write_file(&dir.path().join("a.txt"), b"hello\n");
    let given = dir.path().join("sub").join("..").join("a.txt");
    let snap = read_snapshot(&given, LIMIT).unwrap();
    assert_eq!(snap.display_path, text(&given));
    assert_eq!(
        snap.resolved,
        fs::canonicalize(dir.path().join("a.txt")).unwrap()
    );
    assert_eq!(snap.content, b"hello\n");
}

#[test]
fn read_snapshot_refuses_binary_files_without_echoing_content() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data.bin");
    write_file(&file, b"SENTINEL\0more");
    let error = read_snapshot(&file, LIMIT).unwrap_err();
    assert_eq!(error.code, Exit::Refused);
    assert!(!error.message.contains("SENTINEL"));
    assert_eq!(
        error.message,
        format!(
            "{} looks binary (NUL byte in its first 8192 bytes)",
            text(&file)
        )
    );
}

#[test]
fn read_snapshot_only_probes_the_first_8_kib_for_nul_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let late = dir.path().join("late.txt");
    let mut content = vec![b'a'; BINARY_PROBE_BYTES];
    content.push(0);
    write_file(&late, &content);
    assert!(read_snapshot(&late, LIMIT).is_ok());
    let early = dir.path().join("early.txt");
    let mut content = vec![b'a'; BINARY_PROBE_BYTES - 1];
    content.push(0);
    write_file(&early, &content);
    assert!(read_snapshot(&early, LIMIT).is_err());
}

#[test]
fn read_snapshot_keeps_content_that_is_not_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("latin1.txt");
    write_file(&file, b"caf\xe9\n");
    assert_eq!(read_snapshot(&file, LIMIT).unwrap().content, b"caf\xe9\n");
}

#[test]
fn read_snapshot_enforces_the_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ten.txt");
    write_file(&file, b"0123456789");
    assert!(read_snapshot(&file, 10).is_ok());
    let error = read_snapshot(&file, 9).unwrap_err();
    assert_eq!(error.code, Exit::Refused);
    assert!(error.message.contains(&text(&file)));
    assert!(error.message.contains("9-byte limit"));
    assert_eq!(
        error.message,
        format!("{} is 10 bytes, over the 9-byte limit", text(&file))
    );
}

#[test]
fn read_snapshot_refuses_directories_and_missing_files() {
    let dir = tempfile::tempdir().unwrap();
    let directory = read_snapshot(dir.path(), LIMIT).unwrap_err();
    assert_eq!(directory.code, Exit::Refused);
    assert_eq!(
        directory.message,
        format!("{} is not a regular file", text(dir.path()))
    );
    let missing_path = dir.path().join("missing.txt");
    let missing = read_snapshot(&missing_path, LIMIT).unwrap_err();
    assert_eq!(missing.code, Exit::Usage);
    assert_eq!(
        missing.message,
        format!(
            "cannot read {}: No such file or directory",
            text(&missing_path)
        )
    );
}

#[test]
fn read_snapshot_reads_credential_named_files_like_any_other_file() {
    let dir = tempfile::tempdir().unwrap();
    let content = b"OPENROUTER_API_KEY=SENTINEL\n";
    write_file(&dir.path().join(".env"), content);
    symlink(dir.path().join(".env"), dir.path().join("notes.txt")).unwrap();
    assert_eq!(
        read_snapshot(&dir.path().join("notes.txt"), LIMIT)
            .unwrap()
            .content,
        content
    );
    assert_eq!(
        read_snapshot(&dir.path().join(".env"), LIMIT)
            .unwrap()
            .content,
        content
    );
    fs::create_dir(dir.path().join(".ssh")).unwrap();
    write_file(&dir.path().join(".ssh/id_ed25519"), content);
    assert!(read_snapshot(&dir.path().join(".ssh/id_ed25519"), LIMIT).is_ok());
}

#[test]
fn bounded_packing_counts_framing_and_line_number_overhead() {
    let files = [snapshot("a.txt", b"one\ntwo")];
    let expected = pack_files_unbounded(&files);
    assert_eq!(pack_files(&files, expected.len()).unwrap(), expected);
    let error = pack_files(&files, expected.len() - 1).unwrap_err();
    assert_eq!(error.code, Exit::Refused);
    assert_eq!(
        error.message,
        "packed file context exceeds the aggregate input limit"
    );
    assert!(pack_files(&files, files[0].content.len()).is_err());

    let two = [snapshot("a.txt", b"one\n"), snapshot("b.txt", b"x")];
    let both = pack_files_unbounded(&two);
    assert_eq!(pack_files(&two, both.len()).unwrap(), both);
    assert!(pack_files(&two, both.len() - 1).is_err());
}
