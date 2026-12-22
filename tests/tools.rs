use orchid::platform::paths::RuntimePaths;
use orchid::profile::config::Limits;
use orchid::permissions::ExecutionController;
use orchid::library::{create_session, files_dir_for, read_file_bytes, write_file_text, NewSession};
use orchid::tools::calc::run_calc_sync;
use orchid::tools::exec_web::{
    detect_risky_command, extract_readable_markdown, run_command_tool, run_fetch_url,
    run_python_tool,
};
use orchid::tools::files::{compute_edit_patch, run_edit_file, run_read_file};
use orchid::tools::{dispatch_tool, truncate_output};
use rust_xlsxwriter::Workbook;
use std::io::Write;
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

fn minimal_blank_pdf() -> Vec<u8> {
    let mut pdf = Vec::new();
    let mut offsets = Vec::new();
    pdf.extend_from_slice(b"%PDF-1.4\n");

    let objs = [
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".as_slice(),
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".as_slice(),
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>\nendobj\n".as_slice(),
    ];
    for obj in objs {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj);
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for off in offsets {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n"
        )
        .as_bytes(),
    );
    pdf
}

#[test]
fn test_calc_ast_safety_precision_and_delegation() {
    let res = run_calc_sync("(142800 - 98450) / 142800 * 100").unwrap();
    assert!(res["output"].as_str().unwrap().contains("31.0574"));

    let res_sym = run_calc_sync("Rational(1, 3) + Rational(1, 6)").unwrap();
    assert!(res_sym["output"].as_str().unwrap().contains("1/2"));

    let res_date = run_calc_sync("date(2026, 12, 8) + timedelta(days=7)").unwrap();
    assert_eq!(res_date["output"].as_str().unwrap(), "2026-12-15");

    for evil in [
        "__import__('os').system('calc')",
        "open('secret.txt').read()",
        "(lambda: 1)()",
        "[x for x in range(5)]",
        "2 ** 999999",
    ] {
        assert!(run_calc_sync(evil).is_err(), "Expected error for {evil}");
    }

    // Symbolic algebra explicitly guides delegation to run_python
    let err = run_calc_sync("diff(Symbol('x')**2, Symbol('x'))").unwrap_err();
    assert!(err.contains("run_python"));
    assert!(run_calc_sync("simplify('1 + 2')").is_err());
}

#[test]
fn test_office_and_pdf_read_file() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("tools-test"), preset: "code", model_id: None, ctx: None }).unwrap();
    let sid = s.id;
    let fdir = files_dir_for(&paths, &sid).unwrap();

    // XLSX
    let mut wb = Workbook::new();
    let ws = wb.add_worksheet();
    ws.set_name("Q4").unwrap();
    ws.write_string(0, 0, "Revenue").unwrap();
    ws.write_number(0, 1, 142800).unwrap();
    ws.write_string(1, 0, "COGS").unwrap();
    ws.write_number(1, 1, 98450).unwrap();
    wb.save(fdir.join("budget.xlsx")).unwrap();

    let out_xlsx = run_read_file(&paths, &sid, "budget.xlsx", 1, 150).unwrap();
    let xlsx_txt = out_xlsx["output"].as_str().unwrap();
    assert!(xlsx_txt.contains("Sheet: Q4"));
    assert!(xlsx_txt.contains("142800"));

    // DOCX
    {
        let file = std::fs::File::create(fdir.join("brief.docx")).unwrap();
        let mut zip = ZipWriter::new(file);
        zip.start_file("word/document.xml", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:body><w:p><w:r><w:t>Orchid Executive Summary</w:t></w:r></w:p></w:body>
            </w:document>"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }
    let out_docx = run_read_file(&paths, &sid, "brief.docx", 1, 150).unwrap();
    assert!(out_docx["output"]
        .as_str()
        .unwrap()
        .contains("Orchid Executive Summary"));

    // PPTX
    {
        let file = std::fs::File::create(fdir.join("deck.pptx")).unwrap();
        let mut zip = ZipWriter::new(file);
        zip.start_file("ppt/slides/slide1.xml", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
              <p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Orchid Slide One</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld>
            </p:sld>"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }
    let out_pptx = run_read_file(&paths, &sid, "deck.pptx", 1, 150).unwrap();
    let pptx_txt = out_pptx["output"].as_str().unwrap();
    assert!(pptx_txt.contains("Slide 1"));
    assert!(pptx_txt.contains("Orchid Slide One"));

    // PDF
    std::fs::write(fdir.join("blank.pdf"), minimal_blank_pdf()).unwrap();
    let out_pdf = run_read_file(&paths, &sid, "blank.pdf", 1, 150).unwrap();
    assert!(out_pdf["output"].as_str().unwrap().contains("Page 1"));
}

#[test]
fn test_edit_file_diff_and_ambiguity() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("edit-test"), preset: "code", model_id: None, ctx: None }).unwrap();
    let sid = s.id;

    write_file_text(&paths, &sid, "report.md", "line1\nTBD\nline3\n").unwrap();
    let (_, diff) = compute_edit_patch(&paths, &sid, "report.md", "TBD", "31.06%").unwrap();
    assert!(diff.contains("-TBD"));
    assert!(diff.contains("+31.06%"));

    let res = run_edit_file(&paths, &sid, "report.md", "TBD", "31.06%").unwrap();
    assert_eq!(res["artifacts_changed"], true);
    let saved = String::from_utf8(read_file_bytes(&paths, &sid, "report.md").unwrap()).unwrap();
    assert!(saved.contains("31.06%"));

    write_file_text(&paths, &sid, "dup.txt", "abc\nabc\n").unwrap();
    assert!(compute_edit_patch(&paths, &sid, "dup.txt", "abc", "xyz").is_err());
}

#[test]
fn test_truncation_firewall() {
    let big = "x".repeat(20000);
    let capped = truncate_output(&big, 11000);
    assert!(capped.len() < 11400);
    assert!(capped.contains("[TRUNCATED:"));
}

#[tokio::test]
async fn test_python_and_shell_sandbox() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("exec-test"), preset: "code", model_id: None, ctx: None }).unwrap();
    let sid = s.id;
    let ctrl = ExecutionController::new();

    let py_res = run_python_tool(
        &paths,
        &sid,
        "from pathlib import Path\nPath('generated.txt').write_text('ok')\nprint(6 * 7)",
        &ctrl,
    )
    .await
    .unwrap();
    assert_eq!(py_res["exit_code"], 0);
    assert!(py_res["output"].as_str().unwrap().contains("42"));
    assert_eq!(py_res["artifacts_changed"], true);
    // Temp script must never remain inside work_dir/tmp
    let leftovers: Vec<_> = std::fs::read_dir(paths.chat_tmp_dir(&sid))
        .unwrap()
        .flatten()
        .collect();
    assert!(leftovers.is_empty(), "Expected temp script cleanup");

    let py_fail = run_python_tool(&paths, &sid, "raise SystemExit(3)", &ctrl)
        .await
        .unwrap();
    assert_eq!(py_fail["exit_code"], 3);
    assert_eq!(py_fail["error"], true);
    assert_eq!(py_fail["timed_out"], false);

    // `echo` works in PowerShell (Windows) and sh (elsewhere).
    let ps_res = run_command_tool(&paths, &sid, "echo hello-ps", &ctrl)
        .await
        .unwrap();
    assert_eq!(ps_res["exit_code"], 0);
    assert!(ps_res["output"].as_str().unwrap().contains("hello-ps"));
    assert!(!detect_risky_command("Remove-Item -Recurse -Force .").is_empty());

    // Dispatch calc through tool registry
    let calc_dispatched = dispatch_tool(
        &paths,
        &sid,
        "calc",
        &serde_json::json!({"expression": "factorial(5) + 2"}),
        &ctrl,
    )
    .await;
    assert_eq!(calc_dispatched["output"].as_str().unwrap(), "122");
}

#[tokio::test]
async fn test_fetch_url_blocks_loopback_and_private() {
    assert!(run_fetch_url("http://127.0.0.1:8000/api/config", &Limits::default())
        .await
        .is_err());
    assert!(run_fetch_url("http://localhost:8081/health", &Limits::default()).await.is_err());
    assert!(run_fetch_url("http://169.254.169.254/latest/meta-data", &Limits::default())
        .await
        .is_err());
}

#[test]
fn test_fetch_url_extracts_readable_markdown() {
    // Regression: the old regex used a backreference, panicked on every page,
    // and fetch_url silently returned "(Could not extract readable content)".
    let html = r#"<!doctype html><html><head><title>T</title>
        <style>.x{color:red}</style><script>var secret = "tracking";</script></head>
        <body>
          <nav><a href="/">Home</a> | <a href="/about">About</a></nav>
          <main>
            <h1>Release notes</h1>
            <p>Version <strong>2.0</strong> adds <a href="https://example.com/dry">DRY sampling</a>.</p>
            <ul><li>First item</li><li>Second item</li></ul>
            <aside>Sponsored content</aside>
            <script>alert("x")</script>
          </main>
          <footer>Copyright footer</footer>
        </body></html>"#;
    let md = extract_readable_markdown(html);
    assert!(md.contains("# Release notes"), "{md}");
    assert!(md.contains("**2.0**"), "{md}");
    assert!(md.contains("[DRY sampling](https://example.com/dry)"), "{md}");
    assert!(md.contains("First item") && md.contains("Second item"), "{md}");
    for junk in ["tracking", "alert", "color:red", "Sponsored", "Copyright footer", "About"] {
        assert!(!md.contains(junk), "leaked {junk:?} into: {md}");
    }

    // No <main>: falls back to <body>, still drops non-content tags.
    let md2 = extract_readable_markdown(
        "<html><body><nav>Menu</nav><p>Plain body text.</p><footer>F</footer></body></html>",
    );
    assert_eq!(md2, "Plain body text.");

    // Garbage input never panics.
    let _ = extract_readable_markdown("<<<</div></p><script>");
    let _ = extract_readable_markdown("");
}

#[test]
fn test_calc_bounds_resist_dos_and_date_overflow() {
    use std::time::{Duration, Instant};
    let started = Instant::now();

    // Chained powers used to pass the per-exponent check and allocate huge BigInts.
    for evil in [
        "(10 ** 10000) ** 10000",
        "(2 ** 9000) ** 8",
        "pow(pow(7, 9999), 9999)",
        "factorial(2000) * factorial(2000) * factorial(2000) * factorial(2000)",
        "Rational(1, 3) ** 10000 * Rational(1, 7) ** 10000 * Rational(1, 11) ** 10000",
    ] {
        let err = run_calc_sync(evil).expect_err(evil);
        assert!(err.contains("safety bound"), "{evil}: {err}");
    }
    // Large but in-bound values still work exactly.
    let ok = run_calc_sync("2 ** 10000").unwrap();
    assert!(ok["output"].as_str().unwrap().starts_with("19950631168807583848837421626835850838"));
    assert_eq!(run_calc_sync("1 ** 10000").unwrap()["output"], "1");
    assert_eq!(run_calc_sync("(-1) ** 9999").unwrap()["output"], "-1");

    // Date math must error, never panic.
    for evil in [
        "date(2026, 1, 1) + timedelta(days=999999999)",
        "date(2026, 1, 1) - timedelta(days=999999999)",
        "date(99999999999, 1, 1)",
        "date(2026, -1, 1)",
        "timedelta(days=9223372036854775807)",
        "timedelta(weeks=9223372036854775807)",
        "timedelta(days=100000000) * 2000000000",
        "timedelta(days=100000000000) + timedelta(days=100000000000)",
        "timedelta(fortnights=2)",
    ] {
        assert!(run_calc_sync(evil).is_err(), "expected error for {evil}");
    }
    assert_eq!(
        run_calc_sync("date(2026, 12, 9) + timedelta(weeks=2, days=1)").unwrap()["output"],
        "2026-12-24"
    );

    // A hang would take far longer; 10 s leaves room for slow CI runners.
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "bounded calc took {:?}",
        started.elapsed()
    );
}

/// File-tool fixes from the 2026-12-09 audit (05-agent §7): binaries are
/// refused, read_file reports total lines, list_files filters while walking
/// (so a big tree can't hide matches) and takes path/max_depth, and
/// `@/files/…` points the model at files/.
#[test]
fn test_file_tools_audit_fixes() {
    use orchid::tools::files::run_list_files;
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("audit-tools"), preset: "code", model_id: None, ctx: None }).unwrap();
    let sid = s.id;
    let repo = TempDir::new().unwrap();
    let r = repo.path();
    std::fs::create_dir_all(r.join("zzz_noise")).unwrap();
    for i in 0..2000 {
        std::fs::write(r.join(format!("zzz_noise/n{i:04}.txt")), "x").unwrap();
    }
    std::fs::create_dir_all(r.join("src/deep/er")).unwrap();
    std::fs::write(r.join("src/lib.rs"), "fn a() {}\n").unwrap();
    std::fs::write(r.join("src/deep/er/x.rs"), "fn b() {}\n").unwrap();
    std::fs::write(r.join("icon.ico"), [0u8, 0, 1, 0, 1, 0, 16, 16]).unwrap();
    std::fs::write(r.join("long.txt"), (1..=615).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
    orchid::library::update_meta(&paths, &sid, &serde_json::json!({ "workspace": { "linked_folder": r.to_string_lossy() } })).unwrap();

    // 2000 other files come first: the .rs files are still found.
    let out = run_list_files(&paths, &sid, Some("@"), Some("**/*.rs"), None, None).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.contains("@/src/lib.rs") && out.contains("@/src/deep/er/x.rs"), "{out}");
    let out = run_list_files(&paths, &sid, Some("@"), None, Some("src"), Some(0)).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.contains("@/src/lib.rs") && !out.contains("x.rs"), "max_depth 0 stays in src/: {out}");
    assert!(run_list_files(&paths, &sid, Some("@"), None, Some("../x"), None).is_err());

    let err = run_read_file(&paths, &sid, "@/icon.ico", 1, 3).unwrap_err();
    assert!(err.contains("binary file (.ico, 8 bytes)"), "{err}");
    let out = run_read_file(&paths, &sid, "@/long.txt", 1, 10).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.starts_with("[@/long.txt · lines 1–10 of 615]"), "{out}");

    let err = run_read_file(&paths, &sid, "@/files/index.html", 1, 3).unwrap_err();
    assert!(err.contains("Session files are written files/"), "{err}");
}

/// read_file hides line endings, so edit_file matches without them, gives new
/// lines the ending around them and leaves every other byte alone (05 §7).
#[test]
fn test_edit_file_line_endings() {
    use orchid::tools::files::{preview_edit_file, run_edit_file_many};
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("endings"), preset: "code", model_id: None, ctx: None }).unwrap();
    let file = files_dir_for(&paths, &s.id).unwrap().join("a.txt");
    let edit = |before: &str, edits: &[(&str, &str)]| {
        std::fs::write(&file, before).unwrap();
        let edits: Vec<_> = edits.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let out = run_edit_file_many(&paths, &s.id, "a.txt", &edits);
        let after = std::fs::read_to_string(&file).unwrap();
        out.inspect_err(|_| assert_eq!(after, before, "nothing was changed")).map(|_| after.clone())
    };
    for (what, before, edits, after) in [
        ("several lines", "a\r\nb\r\nc\r\n", &[("a\nb", "a\nx\nb")][..], "a\r\nx\r\nb\r\nc\r\n"),
        ("one line becomes two", "a\r\nb\r\n", &[("b", "x\nb")], "a\r\nx\r\nb\r\n"),
        ("the ending itself", "a\r\nb\r\nc", &[("a\n", "")], "b\r\nc"),
        ("two lines joined", "a\r\nb\r\nc", &[("a\nb", "ab")], "ab\r\nc"),
        ("at the end, no last ending", "a\r\nb", &[("b", "b\nc\n")], "a\r\nb\r\nc\r\n"),
        ("the model sends CRLF", "a\nb\nc\n", &[("a\r\nb", "a\r\nx\r\nb")], "a\nx\nb\nc\n"),
        ("CRLF on both sides", "a\r\nb\r\n", &[("a\r\nb", "x\r\ny")], "x\r\ny\r\n"),
        ("a file with both keeps both", "a\r\nb\nc\r\nd\n", &[("a\nb\nc\nd", "a\nb\nX\nd")], "a\r\nb\nX\r\nd\n"),
        ("one after another", "a\r\nb\r\n", &[("a\nb", "a\nn\nb"), ("n\nb", "n\nm")], "a\r\nn\r\nm\r\n"),
        ("accents", "ñá\r\né\r\nü", &[("ñá\né", "ñó\nê"), ("ê\nü", "ê\n€\nü")], "ñó\r\nê\r\n€\r\nü"),
        ("repeated text", "x\r\naa\r\ny", &[("aa", "aaa\naa")], "x\r\naaa\r\naa\r\ny"),
        ("a file of one line", "ab", &[("b", "b\r\nc")], "ab\r\nc"),
        ("nothing changes", "a\r\nb\r\n", &[("a\nb", "a\nb")], "a\r\nb\r\n"),
    ] {
        assert_eq!(edit(before, edits).as_deref(), Ok(after), "{what}");
    }
    // To the model both places look the same, so it has to say which.
    let err = edit("a\r\nb\r\na\nb\n", &[("a\nb", "x")]).unwrap_err();
    assert!(err.contains("matched 2 times"), "{err}");
    let err = edit("a\r\nb\r\n", &[("a\nb", "x\ny"), ("a\nb", "z")]).unwrap_err();
    assert!(err.contains("edit 2 of 2") && err.contains("not found"), "{err}");
    // Matches that overlap are several places too.
    for file in ["x\r\n}\r\n}\r\n}\r\n", "x\n}\n}\n}\n"] {
        let err = edit(file, &[("}\n}", "}\nNEW\n}")]).unwrap_err();
        assert!(err.contains("matched 2 times"), "{err}");
    }
    assert!(edit("éé\r\né", &[("é\né", "é")]).is_ok());
    assert!(edit("ééé", &[("éé", "x")]).unwrap_err().contains("matched 2 times"));
    // An edit of the endings alone changes nothing, and says so.
    std::fs::write(&file, "a\r\nb\r\n").unwrap();
    let out = run_edit_file(&paths, &s.id, "a.txt", "a\r\nb", "a\nb").unwrap();
    assert!(out["output"].as_str().unwrap().starts_with("Nothing changed") && out["artifacts_changed"] == false, "{out}");
    // Not UTF-8 (Windows-1252 here): refused, and not a byte is touched.
    let old = b"se\xF1or\r\nx\r\ny\r\n";
    std::fs::write(&file, old).unwrap();
    let err = run_edit_file(&paths, &s.id, "a.txt", "x\ny", "x\nz").unwrap_err();
    assert!(err.contains("not UTF-8") && std::fs::read(&file).unwrap() == old, "{err}");
    // The approval card shows the edit, not an error.
    std::fs::write(&file, "a\r\nb\r\n").unwrap();
    let card = preview_edit_file(&paths, &s.id, &serde_json::json!({ "path": "a.txt", "old_text": "a\nb", "new_text": "a\nx" }));
    let card = card["diff"].as_str().unwrap();
    assert!(card.contains("-b") && card.contains("+x") && !card.contains("-a"), "{card}");
}

/// edit_file with several edits (all or nothing), write_file append, and
/// search_files with root, path, case, context and documents (05 §7).
#[test]
fn test_multi_edit_append_and_scoped_search() {
    use orchid::tools::files::{run_edit_file_many, run_search_files_opts, run_write_file_mode, SearchOpts};
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("multi"), preset: "code", model_id: None, ctx: None }).unwrap();
    let sid = s.id;
    write_file_text(&paths, &sid, "page.css", "body { color: red; }\nh1 { color: red; size: 1; }\n").unwrap();

    let e = |a: &str, b: &str| (a.to_string(), b.to_string());
    let out = run_edit_file_many(&paths, &sid, "page.css", &[e("body { color: red; }", "body { color: blue; }"), e("size: 1;", "size: 2rem;")]).unwrap();
    assert!(out["output"].as_str().unwrap().starts_with("Applied 2 edits to files/page.css"), "{out}");
    let err = run_edit_file_many(&paths, &sid, "page.css", &[e("size: 2rem;", "size: 3rem;"), e("not there", "x")]).unwrap_err();
    assert!(err.contains("edit 2 of 2") && err.contains("nothing was changed"), "{err}");
    let now = String::from_utf8(read_file_bytes(&paths, &sid, "page.css").unwrap()).unwrap();
    assert_eq!(now, "body { color: blue; }\nh1 { color: red; size: 2rem; }\n", "all or nothing");

    run_write_file_mode(&paths, &sid, "log.md", "one\n", true).unwrap();
    run_write_file_mode(&paths, &sid, "log.md", "two\n", true).unwrap();
    assert_eq!(read_file_bytes(&paths, &sid, "log.md").unwrap(), b"one\ntwo\n");

    // Documents are searched as text; case and context work.
    let fdir = files_dir_for(&paths, &sid).unwrap();
    let docx = fdir.join("notes.docx");
    {
        let f = std::fs::File::create(&docx).unwrap();
        let mut z = ZipWriter::new(f);
        z.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
        z.write_all(br#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Canary DOCX-7731 here</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
        z.finish().unwrap();
    }
    std::fs::create_dir_all(fdir.join("sub")).unwrap();
    std::fs::write(fdir.join("sub/x.txt"), "before\nThe MATCH line\nafter\n").unwrap();
    let o = |root: Option<&'static str>, path: Option<&'static str>, ci: bool, context: usize| SearchOpts { glob: None, root, path, case_insensitive: ci, context, closed: None };
    let out = run_search_files_opts(&paths, &sid, "DOCX-7731", &o(None, None, false, 0)).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.contains("files/notes.docx:1: Canary DOCX-7731 here"), "{out}");
    let out = run_search_files_opts(&paths, &sid, "match", &o(Some("files"), Some("sub"), true, 1)).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.contains("files/sub/x.txt-1- before") && out.contains("files/sub/x.txt:2: The MATCH line") && out.contains("files/sub/x.txt-3- after"), "{out}");
    let out = run_search_files_opts(&paths, &sid, "match", &o(None, None, false, 0)).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.starts_with("No matches"), "case-sensitive by default: {out}");
    let out = run_search_files_opts(&paths, &sid, "MATCH", &o(None, Some("elsewhere"), false, 0)).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.starts_with("No matches"), "path narrows the search: {out}");
}

/// Live test 2026-12-10: Qwen3.5 sent "a; b", add(...) and .add_days(...).
/// calc now evaluates parts separated by ';' and every error shows the syntax.
#[test]
fn test_calc_parts_and_syntax_hint() {
    let out = run_calc_sync("16384 * 27 + 4291; date(2026, 12, 10) + timedelta(days=90)").unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.contains("= 446659") && out.contains("= 2027-03-10"), "{out}");
    let err = run_calc_sync("add(0, datetime('2026-12-10'), days=90)").unwrap_err();
    assert!(err.contains("Syntax:") && err.contains("timedelta(days=90)"), "{err}");
    let err = run_calc_sync("datetime('2026-12-10').add_days(90)").unwrap_err();
    assert!(err.contains("Syntax:"), "{err}");
}

/// Live test 2026-12-10: in a chat titled "[test] …" PowerShell started in
/// System32 (brackets are wildcards), so `python script.py` couldn't find it.
#[cfg(windows)]
#[tokio::test]
async fn test_run_command_starts_in_files_even_with_brackets_in_the_title() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("[test] it's fizzbuzz"), preset: "code", model_id: None, ctx: None }).unwrap();
    write_file_text(&paths, &s.id, "hello.txt", "hi").unwrap();
    let ctrl = ExecutionController::new();
    let out = run_command_tool(&paths, &s.id, "Get-Content hello.txt", &ctrl).await.unwrap();
    assert_eq!(out["exit_code"], 0, "{out}");
    assert!(out["output"].as_str().unwrap().contains("hi"), "{out}");
}

/// Live test 2026-12-10 (Inkling, Qwen3.5): the root written as "@", "files"
/// or "."; git-ignored files the user names; shell paths with files/ or @/.
#[tokio::test]
async fn test_live_paths_roots_ignored_files_and_command_hints() {
    use orchid::tools::files::{run_list_files, run_search_files_opts, SearchOpts};
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    let s = create_session(&paths, NewSession { title: Some("live-paths"), preset: "code", model_id: None, ctx: None }).unwrap();
    let sid = s.id;
    write_file_text(&paths, &sid, "app.py", "print('ok')").unwrap();
    let ctrl = ExecutionController::new();

    // No linked folder: commands run inside files/, so files/app.py fails
    // and says why; ORCHID_FILES points at files/.
    let out = run_python_tool(&paths, &sid, "print(open('files/app.py').read())", &ctrl).await.unwrap();
    assert!(out["output"].as_str().unwrap().contains("drop the files/ prefix"), "{out}");
    let out = run_python_tool(&paths, &sid, "import os; print(open(os.path.join(os.environ['ORCHID_FILES'], 'app.py')).read())", &ctrl).await.unwrap();
    assert_eq!(out["exit_code"], 0, "{out}");
    let out = run_list_files(&paths, &sid, Some("files"), None, Some("files"), None).unwrap()["output"].as_str().unwrap().to_string();
    assert!(out.contains("files/app.py"), "{out}");

    // Linked folder with a .gitignore.
    let repo = TempDir::new().unwrap();
    let r = repo.path();
    std::fs::write(r.join(".gitignore"), "*.tmp\nbuild_junk/\n").unwrap();
    std::fs::write(r.join("notes.txt"), "hello scratch").unwrap();
    std::fs::write(r.join("scratch.tmp"), "x").unwrap();
    std::fs::create_dir_all(r.join("build_junk")).unwrap();
    orchid::library::update_meta(&paths, &sid, &serde_json::json!({ "workspace": { "linked_folder": r.to_string_lossy() } })).unwrap();

    for root_path in ["@", ".", "@/.", "\"@/\""] {
        let out = run_list_files(&paths, &sid, Some("@"), None, Some(root_path), None).unwrap()["output"].as_str().unwrap().to_string();
        assert!(out.contains("- @/notes.txt"), "{root_path}: {out}");
        assert!(!out.contains("@/./"), "{root_path}: {out}");
        assert!(out.contains("Hidden by .gitignore (still usable by path): build_junk/, scratch.tmp"), "{root_path}: {out}");
        let found = run_search_files_opts(&paths, &sid, "scratch", &SearchOpts { root: Some("@"), path: Some(root_path), ..SearchOpts::default() }).unwrap();
        assert!(found["output"].as_str().unwrap().contains("@/notes.txt"), "{root_path}: {found}");
    }
    let out = run_python_tool(&paths, &sid, "open('@/notes.txt')", &ctrl).await.unwrap();
    assert!(out["output"].as_str().unwrap().contains("drop the @/ prefix"), "{out}");
    let out = run_python_tool(&paths, &sid, "print(open('notes.txt').read())", &ctrl).await.unwrap();
    assert_eq!(out["exit_code"], 0, "{out}");

    // read_file without @/ for a file of the linked folder names the right path.
    let err = run_read_file(&paths, &sid, "notes.txt", 1, 150).unwrap_err();
    assert!(err.contains("There is @/notes.txt in the linked folder"), "{err}");
}


#[tokio::test]
async fn test_phase_7_12_run_command_typed_errors_and_fetch_arg_validation() {
    let tmp = TempDir::new().unwrap();
    let paths = RuntimePaths::for_test(tmp.path(), false);
    paths.ensure_dirs().unwrap();
    let sid = create_session(&paths, NewSession { title: Some("p712"), preset: "code", model_id: None, ctx: None }).unwrap().id;
    let ctrl = ExecutionController::new();

    // Non-zero exit keeps "Exit code:" prefix and tags [exit_code].
    let fail = run_command_tool(&paths, &sid, "exit 3", &ctrl).await.unwrap();
    assert_eq!(fail["exit_code"], 3);
    assert_eq!(fail["timed_out"], false);
    assert!(fail["output"].as_str().unwrap().starts_with("Exit code: 3 [exit_code]"), "{fail}");

    // Timeout emits Error [timeout] + Hint and sets timed_out: true.
    let mut cfg = orchid::profile::config::load_config(&paths).unwrap();
    cfg.limits.run_command_timeout_s = 6;
    orchid::profile::config::save_config(&paths, cfg).unwrap();
    let slow = run_command_tool(&paths, &sid, "echo early-line; sleep 20", &ctrl).await.unwrap();
    assert_eq!(slow["timed_out"], true, "{slow}");
    let sout = slow["output"].as_str().unwrap();
    assert!(sout.starts_with("Error [timeout]:") && sout.contains("Hint:"), "{sout}");
    assert!(sout.contains("early-line"), "what it printed is kept: {sout}");

    // dispatch_tool validates negative offset and zero max_chars on fetch_url.
    let bad_off = orchid::tools::dispatch_tool(
        &paths,
        &sid,
        "fetch_url",
        &serde_json::json!({ "url": "https://example.com", "offset": -5 }),
        &ctrl,
    )
    .await;
    assert_eq!(bad_off["error"], true);
    assert!(bad_off["output"].as_str().unwrap().contains("Error [invalid_arg]:"), "{bad_off}");

    let bad_max = orchid::tools::dispatch_tool(
        &paths,
        &sid,
        "fetch_url",
        &serde_json::json!({ "url": "https://example.com", "max_chars": 0 }),
        &ctrl,
    )
    .await;
    assert_eq!(bad_max["error"], true);
    assert!(bad_max["output"].as_str().unwrap().contains("Error [invalid_arg]:"), "{bad_max}");
}

/// `path` of list and search stays in the workspace, and a link inside it
/// counts as the place it leads to.
#[cfg(windows)]
#[test]
fn list_and_search_paths_follow_links_and_stay_inside() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (repo, outside) = (tmp.path().join("repo"), tmp.path().join("outside"));
    for (f, text) in [(repo.join(".gitignore"), "docs/\n"), (repo.join("docs/a.txt"), "NEEDLE"), (repo.join("src/b.txt"), "NEEDLE"), (outside.join("c.txt"), "NEEDLE")] {
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, text).unwrap();
    }
    for (link, to) in [("open", repo.join("docs")), ("code", repo.join("src")), ("out", outside.clone())] {
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(repo.join(link)).arg(to).output().unwrap().status.success());
    }
    let paths = RuntimePaths::for_test(&tmp.path().join("home"), false);
    paths.ensure_dirs().unwrap();
    let mut meta = orchid::library::create_session(&paths, NewSession { title: Some("t"), preset: "assistant", model_id: None, ctx: None }).unwrap();
    meta.workspace.linked_folder = Some(repo.to_string_lossy().into_owned());
    orchid::library::save_meta(&paths, &mut meta).unwrap();
    let search = |path: &str| {
        let o = orchid::tools::files::SearchOpts { root: Some("@"), path: Some(path), ..orchid::tools::files::SearchOpts::default() };
        orchid::tools::files::run_search_files_opts(&paths, &meta.id, "NEEDLE", &o).map(|v| v["output"].as_str().unwrap().to_string())
    };
    let list = |path: &str| orchid::tools::files::run_list_files(&paths, &meta.id, Some("@"), None, Some(path), None).map(|v| v["output"].as_str().unwrap().to_string());
    assert!(search("@/open").unwrap().starts_with("No matches"));
    assert!(search("@/code").unwrap().contains("@/src/b.txt:1:"));
    assert!(!list("@/open").unwrap().contains("a.txt (") && list("@/code").unwrap().contains("@/src/b.txt"));
    let abs = outside.to_string_lossy().into_owned();
    for path in ["@/out", abs.as_str(), "Z:/nowhere"] {
        assert!(search(path).unwrap_err().contains("escapes"), "{path}");
        assert!(list(path).unwrap_err().contains("escapes"), "{path}");
    }
}
