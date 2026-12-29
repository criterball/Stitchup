//! After Redact, no way of writing the document may bring the removed text
//! along: Save (signed and unsigned), Save As, Sign, Compress, recovery files.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document as PdfDoc, Object, Stream};
use serde_json::json;
use stitchup_lib::commands::*;

const SECRET: &str = "PLAINSECRET";
const BOX: [f64; 4] = [40.0, 90.0, 200.0, 130.0];

fn workspace(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stitchup-redact-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_pdf(path: &Path) {
    let mut d = PdfDoc::with_version("1.7");
    let font = d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let show = |y: i64, s: &str| vec![Operation::new("BT", vec![]), Operation::new("Tf", vec!["F1".into(), 12.into()]), Operation::new("Td", vec![50.into(), y.into()]), Operation::new("Tj", vec![Object::string_literal(s)]), Operation::new("ET", vec![])];
    let c = Content { operations: [show(100, SECRET), show(300, "STAYSHERE")].concat() }.encode().unwrap();
    let c = d.add_object(Stream::new(dictionary! {}, c));
    let pages = d.new_object_id();
    let page = d.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()], "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } }, "Contents" => c });
    let field = d.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("f"), "V" => Object::string_literal(SECRET), "Rect" => vec![60.into(), 95.into(), 100.into(), 110.into()] });
    d.get_object_mut(page).unwrap().as_dict_mut().unwrap().set("Annots", vec![Object::Reference(field)]);
    d.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into());
    let cat = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages, "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(field)] } });
    d.trailer.set("Root", cat);
    d.save(path).unwrap();
}

fn text_in(o: &Object, out: &mut Vec<u8>) {
    match o {
        Object::String(s, _) => out.extend(s),
        Object::Array(a) => a.iter().for_each(|o| text_in(o, out)),
        Object::Dictionary(d) => d.iter().for_each(|(_, o)| text_in(o, out)),
        Object::Stream(s) => {
            s.dict.iter().for_each(|(_, o)| text_in(o, out));
            out.extend(s.decompressed_content().unwrap_or_else(|_| s.content.clone()));
        }
        _ => {}
    }
}

/// Is `word` anywhere in the file: raw, in a string or in an unpacked stream,
/// in any revision (a file keeps earlier versions before each %%EOF)?
fn holds(file: &[u8], word: &str) -> bool {
    let mut all = file.to_vec();
    let ends: Vec<usize> = file.windows(5).enumerate().filter(|(_, w)| w == b"%%EOF").map(|(i, _)| i + 5).collect();
    for end in ends {
        if let Ok(d) = PdfDoc::load_mem(&file[..end]) {
            d.objects.values().for_each(|o| text_in(o, &mut all));
        }
    }
    all.windows(word.len()).any(|w| w == word.as_bytes())
}

fn clean(path: &Path, how: &str) {
    let b = std::fs::read(path).unwrap();
    assert!(!holds(&b, SECRET), "{how}: the removed text is still in the file");
    assert!(holds(&b, "STAYSHERE"), "{how}: other text was lost");
}

fn opened(path: &Path) -> Mutex<SessionState> {
    let st = Mutex::new(SessionState::default());
    open_document_inner(&st, path.to_string_lossy().into_owned()).unwrap();
    st
}

#[test]
fn every_way_of_writing_leaves_the_removed_text_out() {
    let dir = workspace("all");
    let src = dir.join("a.pdf");
    write_pdf(&src);
    assert!(holds(&std::fs::read(&src).unwrap(), SECRET));
    let st = opened(&src);
    redact_area_inner(&st, 1, BOX).unwrap();
    let to = |n: &str| dir.join(n).to_string_lossy().into_owned();

    commit_export_inner(&st, to("export.pdf"), true).unwrap();
    clean(&dir.join("export.pdf"), "Save As");
    save_compressed_inner(&st, to("small.pdf"), None, None).unwrap();
    clean(&dir.join("small.pdf"), "Compress");
    sign_document_inner(&st, to("signed.pdf"), json!({ "name": "Test" })).unwrap();
    clean(&dir.join("signed.pdf"), "Sign");

    assert_eq!(save_recovery_inner(&st).unwrap(), 1);
    let rec = std::env::temp_dir().join("stitchup-recovery");
    let mine: Vec<_> = std::fs::read_dir(&rec).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "pdf") && p.to_string_lossy().contains(&format!("rec_{}_", std::process::id()))).collect();
    assert_eq!(mine.len(), 1);
    clean(&mine[0], "recovery");
    clear_recovery().unwrap();

    save_document_inner(&st).unwrap();
    clean(&src, "Save");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn undo_and_redo_restore_text_and_field() {
    let dir = workspace("undo");
    let src = dir.join("a.pdf");
    write_pdf(&src);
    let st = opened(&src);
    let full = |n: &str| {
        let p = dir.join(n);
        commit_export_inner(&st, p.to_string_lossy().into_owned(), true).unwrap();
        PdfDoc::load(&p).unwrap()
    };
    let field = |d: &PdfDoc| d.objects.values().filter_map(|o| o.as_dict().ok()).any(|d| d.get(b"V").and_then(Object::as_str).ok() == Some(SECRET.as_bytes()));
    redact_area_inner(&st, 1, BOX).unwrap();
    assert!(!field(&full("1.pdf")));
    undo_inner(&st).unwrap();
    let d = full("2.pdf");
    assert!(field(&d) && d.extract_text(&[1]).unwrap().contains(SECRET));
    redo_inner(&st).unwrap();
    let d = full("3.pdf");
    assert!(!field(&d) && !d.extract_text(&[1]).unwrap().contains(SECRET));
    clean(&dir.join("3.pdf"), "after redo");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn saving_a_redacted_signed_pdf_drops_the_signed_version() {
    let dir = workspace("signed");
    let (plain, src) = (dir.join("plain.pdf"), dir.join("signed.pdf"));
    write_pdf(&plain);
    sign_document_inner(&opened(&plain), src.to_string_lossy().into_owned(), json!({ "name": "Test" })).unwrap();
    assert!(holds(&std::fs::read(&src).unwrap(), SECRET));
    let st = opened(&src);
    let r = redact_area_inner(&st, 1, BOX).unwrap();
    assert_eq!(r["report"]["signed"], true, "the user is told");
    // Signing again (another file) first, then Save over the signed file.
    let again = dir.join("again.pdf");
    sign_document_inner(&st, again.to_string_lossy().into_owned(), json!({ "name": "Second" })).unwrap();
    clean(&again, "Sign again");
    save_document_inner(&st).unwrap();
    clean(&src, "Save (signed)");
    // Undo, redact elsewhere, save: the text is back, the other one is gone.
    undo_inner(&st).unwrap();
    redact_area_inner(&st, 1, [40.0, 290.0, 200.0, 330.0]).unwrap();
    save_document_inner(&st).unwrap();
    let b = std::fs::read(&src).unwrap();
    assert!(holds(&b, SECRET) && !holds(&b, "STAYSHERE"));
    std::fs::remove_dir_all(&dir).unwrap();
}
