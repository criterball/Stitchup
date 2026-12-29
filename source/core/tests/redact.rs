//! Redaction is judged by the SAVED FILE: every stream (decompressed) and every
//! string in it is searched for what was under the box.

use lopdf::{dictionary, Document as PdfDoc, Object, ObjectId, Stream, StringFormat};
use stitchup_core::{docops, objects, ops, sign};

fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn strings(o: &Object, out: &mut Vec<u8>) {
    match o {
        Object::String(s, _) => out.extend(s.iter().chain(b"\n")),
        Object::Array(a) => a.iter().for_each(|o| strings(o, out)),
        Object::Dictionary(d) => d.iter().for_each(|(_, o)| strings(o, out)),
        Object::Stream(s) => {
            s.dict.iter().for_each(|(_, o)| strings(o, out));
            out.extend(s.decompressed_content().unwrap_or_else(|_| s.content.clone()));
            out.push(b'\n');
        }
        _ => {}
    }
}

/// Everything readable in a file: raw bytes, all strings, all streams.
fn everything(file: &[u8]) -> Vec<u8> {
    let mut out = file.to_vec();
    PdfDoc::load_mem(file).unwrap().objects.values().for_each(|o| strings(o, &mut out));
    out
}

fn image(w: i64, h: i64, data: Vec<u8>) -> Stream {
    Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w, "Height" => h, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8 }, data)
}

/// One page (400 x 400) with `content` and XObjects; Helvetica is /F1.
fn page(content: &str, xobjects: Vec<(&str, Stream)>, more: impl FnOnce(&mut PdfDoc, ObjectId)) -> PdfDoc {
    let mut d = PdfDoc::with_version("1.7");
    let font = d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let mut xo = lopdf::Dictionary::new();
    for (n, s) in xobjects {
        let id = d.add_object(s);
        xo.set(n, Object::Reference(id));
    }
    // Groups name each other through the page's resources.
    let res = d.add_object(dictionary! { "Font" => dictionary! { "F1" => font }, "XObject" => xo });
    let c = d.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let pages = d.new_object_id();
    let p = d.add_object(dictionary! { "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 400.into(), 400.into()], "Resources" => res, "Contents" => c });
    d.objects.insert(pages, dictionary! { "Type" => "Pages", "Kids" => vec![p.into()], "Count" => 1 }.into());
    let cat = d.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    d.trailer.set("Root", cat);
    more(&mut d, p);
    d
}

fn form(content: &str, matrix: [i64; 6]) -> Stream {
    let m: Vec<Object> = matrix.iter().map(|v| (*v).into()).collect();
    Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 400.into(), 400.into()], "Matrix" => m }, content.as_bytes().to_vec())
}

const BOX: [f64; 4] = [40.0, 90.0, 200.0, 130.0];

fn check(d: &mut PdfDoc, rect: [f64; 4], gone: &[&str], kept: &[&str]) -> objects::RedactReport {
    let mut before = d.clone();
    let mut raw = vec![];
    before.save_to(&mut raw).unwrap();
    let all = everything(&raw);
    for g in gone {
        assert!(has(&all, g.as_bytes()), "test document lacks {g}");
    }
    let (rep, _) = objects::redact(d, 1, rect).unwrap();
    let dir = std::env::temp_dir().join(format!("stitchup-redact-{}-{:?}", std::process::id(), std::thread::current().id()));
    let out = dir.join("out.pdf");
    ops::commit_export(d, &out).unwrap();
    let exported = std::fs::read(&out).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let (small, _) = docops::compressed_bytes_with(d, None, 75).unwrap();
    for (how, file) in [("export", &exported), ("compressed", &small)] {
        let all = everything(file);
        for g in gone {
            assert!(!has(&all, g.as_bytes()), "{how}: {g} is still in the file");
        }
        for k in kept {
            assert!(has(&all, k.as_bytes()), "{how}: {k} was lost");
        }
    }
    let mut enc = docops::encrypted_copy(d, "pw", "pw").unwrap();
    let mut bytes = vec![];
    enc.save_to(&mut bytes).unwrap();
    let mut open = PdfDoc::load_mem(&bytes).unwrap();
    if open.is_encrypted() {
        open.decrypt("pw").unwrap();
    }
    let mut all = vec![];
    open.objects.values().for_each(|o| strings(o, &mut all));
    for g in gone {
        assert!(!has(&all, g.as_bytes()), "encrypted: {g} is still in the file");
    }
    rep
}

#[test]
fn page_text_is_gone_from_the_file() {
    let mut d = page("BT /F1 12 Tf 50 100 Td (PLAINSECRET) Tj 0 100 Td (STAYSHERE) Tj ET", vec![], |_, _| {});
    let rep = check(&mut d, BOX, &["PLAINSECRET"], &["STAYSHERE"]);
    assert_eq!(rep.glyphs_removed, 11);
}

#[test]
fn removed_letters_leave_one_gap_not_their_widths() {
    let mut d = page("BT /F1 12 Tf 50 100 Td (Name: Wilma end) Tj (NEXT) Tj ET", vec![], |_, _| {});
    // "Name: " is 37.35 pt wide, "Wilma" about 31.
    check(&mut d, [89.0, 95.0, 117.0, 112.0], &["Wilma"], &["Name: ", " end", "NEXT"]);
    let ops = d.get_and_decode_page_content(*d.get_pages().get(&1).unwrap()).unwrap().operations;
    let tj = ops.iter().find(|o| o.operator == "TJ").unwrap().operands[0].as_array().unwrap().clone();
    assert_eq!(tj.len(), 3, "{tj:?}");
}

#[test]
fn text_and_images_in_nested_groups_are_gone() {
    let outer = form("q 1 0 0 1 20 0 cm /Inner Do Q BT /F1 12 Tf 10 300 Td (OUTERSTAYS) Tj ET", [1, 0, 0, 1, 10, 0]);
    let inner = form("BT /F1 12 Tf 30 100 Td (GROUPSECRET) Tj 0 100 Td (INNERSTAYS) Tj ET q 20 0 0 10 40 110 cm /Pic Do Q", [1, 0, 0, 1, 0, 0]);
    let mut d = page("/Outer Do", vec![("Outer", outer), ("Inner", inner), ("Pic", image(4, 2, b"GRPPIXEL".to_vec()))], |_, _| {});
    let rep = check(&mut d, BOX, &["GROUPSECRET", "GRPPIXEL"], &["OUTERSTAYS", "INNERSTAYS"]);
    assert_eq!((rep.glyphs_removed, rep.images_removed), (11, 1));
}

#[test]
fn group_drawn_twice_keeps_the_copy_outside_the_box() {
    let g = form("BT /F1 12 Tf 0 0 Td (TWICE) Tj ET", [1, 0, 0, 1, 0, 0]);
    let mut d = page("q 1 0 0 1 50 100 cm /G Do Q q 1 0 0 1 50 300 cm /G Do Q", vec![("G", g)], |_, _| {});
    let rep = check(&mut d, BOX, &[], &["TWICE"]);
    assert_eq!(rep.glyphs_removed, 5);
    let left = objects::list(&d, 1).unwrap().into_iter().filter(|o| o.text == "TWICE").count();
    assert_eq!(left, 1);
}

#[test]
fn images_are_removed_or_blanked() {
    let mut d = page("q 40 0 0 20 50 100 cm /Pic Do Q q 40 0 0 20 100 100 cm BI /W 4 /H 2 /CS /G /BPC 8 ID INLINEPX EI Q\n", vec![("Pic", image(4, 3, b"IMAGEPIXELS!".to_vec()))], |_, _| {});
    assert_eq!(check(&mut d, BOX, &["IMAGEPIXELS!", "INLINEPX"], &[]).images_removed, 2);

    // The left half (x 0..100) of a 10 x 1 image is under the box.
    let mut d = page("q 200 0 0 40 0 100 cm /Pic Do Q", vec![("Pic", image(10, 1, b"LEFT.RIGHT".to_vec()))], |_, _| {});
    let rep = check(&mut d, [0.0, 90.0, 99.0, 150.0], &["LEFT"], &["RIGHT"]);
    assert_eq!((rep.images_removed, rep.images_covered), (0, 1));
}

#[test]
fn inline_image_elsewhere_survives() {
    let mut d = page("BT /F1 12 Tf 50 100 Td (SECRET) Tj ET q 40 0 0 20 300 300 cm BI /W 4 /H 2 /CS /G /BPC 8 ID INLINEPX EI Q\n", vec![], |_, _| {});
    check(&mut d, BOX, &["SECRET"], &["ID INLINEPX EI"]);
}

#[test]
fn deleting_text_keeps_inline_image() {
    let mut d = page("BT /F1 12 Tf 50 100 Td (SECRET) Tj ET q 40 0 0 20 300 300 cm BI /W 4 /H 2 /CS /G /BPC 8 ID INLINEPX EI Q BT /F1 12 Tf 50 200 Td (AFTER) Tj ET\n", vec![], |_, _| {});
    let id = objects::list(&d, 1).unwrap().into_iter().find(|o| o.text == "SECRET").unwrap().id;
    objects::delete(&mut d, 1, &[id]).unwrap();
    let b = ops::clean_bytes(&d).unwrap();
    let all = everything(&b);
    assert!(has(&all, b"ID INLINEPX EI") && has(&all, b"(AFTER)"));
}

#[test]
fn partly_covered_jpeg_is_blanked() {
    let mut jpg = vec![];
    jpeg_encoder::Encoder::new(&mut jpg, 95).encode(&[200u8; 64 * 64], 64, 64, jpeg_encoder::ColorType::Luma).unwrap();
    let mut s = image(64, 64, jpg);
    s.dict.set("Filter", "DCTDecode");
    let mut d = page("q 100 0 0 100 0 0 cm /Pic Do Q", vec![("Pic", s)], |_, _| {});
    objects::redact(&mut d, 1, [0.0, 0.0, 50.0, 100.0]).unwrap();
    let d = PdfDoc::load_mem(&ops::clean_bytes(&d).unwrap()).unwrap();
    let pics: Vec<_> = d.objects.values().filter_map(|o| o.as_stream().ok()).filter(|s| s.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image")).collect();
    assert_eq!(pics.len(), 1);
    let px = jpeg_decoder::Decoder::new(&pics[0].content[..]).decode().unwrap();
    assert!(px[64 * 30 + 10] < 20 && px[64 * 30 + 55] > 180);
}

#[test]
fn unreadable_partly_covered_image_refuses_and_changes_nothing() {
    let mut s = image(64, 64, b"CCITTDATA".to_vec());
    s.dict.set("Filter", "CCITTFaxDecode");
    let mut d = page("BT /F1 12 Tf 50 100 Td (SECRET) Tj ET q 300 0 0 300 0 0 cm /Pic Do Q", vec![("Pic", s)], |_, _| {});
    let before = d.objects.clone();
    assert!(objects::redact(&mut d, 1, BOX).is_err());
    assert_eq!(d.objects, before);
}

#[test]
fn unreadable_page_content_refuses() {
    let mut d = page("BT /F1 12 Tf 50 100 Td (SECRET) Tj ET", vec![], |d, _| {
        for o in d.objects.values_mut() {
            if let Ok(s) = o.as_stream_mut() {
                s.dict.set("Filter", "UnknownDecode");
            }
        }
    });
    assert!(objects::redact(&mut d, 1, BOX).is_err());
}

#[test]
fn drawings_under_the_box_are_removed() {
    // Four outlined "letters" in one path; the first two are under the box.
    let mut d = page("50 100 m 58 100 l 54 111 l h 60 100 m 68 100 l 64 112 l h 300 100 m 308 100 l 304 113 l h 310 100 m 318 100 l 314 114 l h f", vec![], |_, _| {});
    let rep = check(&mut d, BOX, &["54 111", "64 112"], &["304 113", "314 114"]);
    assert_eq!((rep.drawings_removed, rep.drawings_covered), (1, 0));
}

#[test]
fn bitmap_font_text_is_measured_with_its_own_matrix() {
    let mut d = page("BT /T3 1 Tf 50 100 Td (aaaaaaaa) Tj ET", vec![], |d, _| {
        let glyph = d.add_object(Stream::new(dictionary! {}, b"10 0 0 0 10 10 d1 0 0 10 10 re f".to_vec()));
        let t3 = d.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type3", "FontMatrix" => vec![1.into(), 0.into(), 0.into(), 1.into(), 0.into(), 0.into()], "FontBBox" => vec![0.into(), 0.into(), 0.into(), 0.into()], "FirstChar" => 97, "LastChar" => 97, "Widths" => vec![10.into()], "CharProcs" => dictionary! { "a" => glyph }, "Encoding" => dictionary! { "Differences" => vec![97.into(), "a".into()] } });
        for o in d.objects.values_mut() {
            if let Ok(f) = o.as_dict_mut().and_then(|r| r.get_mut(b"Font")).and_then(Object::as_dict_mut) {
                f.set("T3", t3);
            }
        }
    });
    // Letters are 10 pt wide: 90..110 covers the fifth and sixth.
    assert_eq!(objects::redact(&mut d, 1, [91.0, 102.0, 109.0, 106.0]).unwrap().0.glyphs_removed, 2);
}

#[test]
fn notes_fields_and_hidden_texts_are_gone() {
    let text = |s: &str| Object::String(s.as_bytes().to_vec(), StringFormat::Literal);
    let mut d = page("/Span << /MCID 0 /ActualText (ACTUALSECRET) >> BDC BT /F1 12 Tf 50 100 Td (PLAINSECRET) Tj ET EMC", vec![], |d, p| {
        let rect = || -> Object { vec![60.into(), 95.into(), 100.into(), 110.into()].into() };
        let note = d.new_object_id();
        let popup = d.add_object(dictionary! { "Subtype" => "Popup", "Parent" => note, "Rect" => vec![300.into(), 300.into(), 350.into(), 350.into()], "Contents" => text("POPUPSECRET") });
        d.objects.insert(note, dictionary! { "Subtype" => "Text", "Rect" => rect(), "Contents" => text("NOTESECRET"), "Popup" => popup }.into());
        let reply = d.add_object(dictionary! { "Subtype" => "Text", "IRT" => note, "Rect" => vec![300.into(), 300.into(), 350.into(), 350.into()], "Contents" => text("REPLYSECRET") });
        let far = d.add_object(dictionary! { "Subtype" => "Text", "Rect" => vec![300.into(), 300.into(), 350.into(), 350.into()], "Contents" => text("FARNOTE") });
        let parent = d.new_object_id();
        let widget = d.add_object(dictionary! { "Subtype" => "Widget", "Parent" => parent, "Rect" => rect() });
        d.objects.insert(parent, dictionary! { "FT" => "Tx", "T" => text("f"), "V" => text("FIELDSECRET"), "Kids" => vec![widget.into()] }.into());
        let elem = d.new_object_id();
        let tree = d.add_object(dictionary! { "Type" => "StructTreeRoot", "K" => elem });
        d.objects.insert(elem, dictionary! { "S" => "P", "P" => tree, "Pg" => p, "K" => 0, "Alt" => text("ALTSECRET") }.into());
        d.get_object_mut(p).unwrap().as_dict_mut().unwrap().set("Annots", vec![note.into(), popup.into(), reply.into(), far.into(), widget.into()]);
        let root = d.trailer.get(b"Root").unwrap().as_reference().unwrap();
        let cat = d.get_object_mut(root).unwrap().as_dict_mut().unwrap();
        cat.set("AcroForm", dictionary! { "Fields" => vec![parent.into()] });
        cat.set("StructTreeRoot", tree);
    });
    let rep = check(&mut d, BOX, &["PLAINSECRET", "ACTUALSECRET", "NOTESECRET", "POPUPSECRET", "REPLYSECRET", "FIELDSECRET", "ALTSECRET"], &["FARNOTE"]);
    assert_eq!(rep.annotations_removed, 2);
}

#[test]
fn redacted_pdf_is_never_an_incremental_update() {
    let mut d = page("BT /F1 12 Tf 50 100 Td (PLAINSECRET) Tj 0 100 Td (SECONDSECRET) Tj ET", vec![], |_, _| {});
    let original = ops::clean_bytes(&d).unwrap();
    let start = d.clone();
    let mut d = { d = PdfDoc::load_mem(&original).unwrap(); d };
    objects::redact(&mut d, 1, BOX).unwrap();
    assert!(docops::incremental_update(&original, &d).is_err());
    // Saved, undone, then redacted elsewhere: the saved file still has the second text.
    let saved = ops::clean_bytes(&d).unwrap();
    let mut other = PdfDoc::load_mem(&ops::clean_bytes(&start).unwrap()).unwrap();
    objects::redact(&mut other, 1, [40.0, 190.0, 200.0, 230.0]).unwrap();
    assert!(docops::incremental_update(&saved, &other).is_err());
    // Later edits of the saved redacted file may be appended again.
    assert!(docops::incremental_update(&saved, &PdfDoc::load_mem(&saved).unwrap()).is_ok());
    // Signing the redacted document doesn't bring the old version along.
    let spec: sign::SignSpec = serde_json::from_value(serde_json::json!({ "name": "Test" })).unwrap();
    assert!(!has(&everything(&sign::sign_document(&d, &spec).unwrap()), b"PLAINSECRET"));
}
