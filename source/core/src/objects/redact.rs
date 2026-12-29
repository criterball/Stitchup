//! TRUE redaction: what is under the box is taken out of the document, on the
//! page and inside grouped drawings (form XObjects), and nothing of it stays
//! reachable: text, whole images, the covered pixels of partly covered images,
//! annotations with their pop-ups and replies, form field values, and the
//! hidden texts that repeat page content (ActualText, Alt, E).
//!
//! The old streams stay in memory as unreferenced objects, so undo works; every
//! save drops unreferenced objects (`ops::clean_bytes`), and a redacted document
//! is never saved as an incremental update, which would keep the old version.
//!
//! If something under the box can't be taken out safely, the whole redaction is
//! refused and the document stays as it was.

use std::collections::{BTreeSet, HashSet};

use super::*;

/// Page dictionary key listing a random mark per redaction on that page (see
/// `docops::incremental_update`).
pub(crate) const MARK: &[u8] = b"StitchupRedactions";

const HIDDEN_TEXT: [&[u8]; 3] = [b"ActualText", b"Alt", b"E"];

/// Objects changed in place, with their state before (None: didn't exist).
pub type Journal = Vec<(ObjectId, Option<Object>)>;

fn put(doc: &mut PdfDoc, log: &mut Journal, id: ObjectId, o: Object) {
    if !log.iter().any(|(i, _)| *i == id) {
        log.push((id, doc.objects.get(&id).cloned()));
    }
    doc.objects.insert(id, o);
}

fn dict_of(doc: &PdfDoc, o: &Object) -> Option<lopdf::Dictionary> {
    match o {
        Object::Dictionary(d) => Some(d.clone()),
        Object::Reference(id) => doc.get_object(*id).ok()?.as_dict().ok().cloned(),
        _ => None,
    }
}

fn array_of(doc: &PdfDoc, o: &Object) -> Vec<Object> {
    match o {
        Object::Array(a) => a.clone(),
        Object::Reference(id) => doc.get_object(*id).and_then(Object::as_array).cloned().unwrap_or_default(),
        _ => vec![],
    }
}

/// Page-space box of a glyph, generous where the font says little.
fn glyph_area(s: &Show, f: &FontInfo, x: f64, adv: f64) -> [f64; 4] {
    let (x0, x1) = if adv.abs() < 0.2 * s.size.abs() { (x - 0.3 * s.size, x + 0.3 * s.size) } else { (x, x + adv) };
    bbox(&s.trm, x0, s.rise + f.extent.0 * s.size, x1, s.rise + f.extent.1 * s.size)
}

/// True when the text place is set anew before the next text is shown, so a
/// gap left at the end of this one (it tells the removed text's width) can go.
fn placed_anew(ops: &[Operation], after: usize) -> bool {
    ops[after + 1..].iter().find_map(|o| match o.operator.as_str() {
        "Tj" | "TJ" => Some(false),
        "Td" | "TD" | "Tm" | "T*" | "ET" | "'" | "\"" => Some(true),
        _ => None,
    }).unwrap_or(true)
}

/// Inline images (BI … EI) with their CTM; `Interpreted` doesn't list them.
fn inline_images(ops: &[Operation], ctm0: M) -> Vec<(usize, M)> {
    let (mut ctm, mut stack, mut out) = (ctm0, vec![], vec![]);
    for (i, op) in ops.iter().enumerate() {
        match op.operator.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap_or(ctm),
            "cm" => {
                let v: Vec<f64> = op.operands.iter().filter_map(|o| o.as_float().ok().map(|f| f as f64)).collect();
                if v.len() == 6 {
                    ctm = mul(&[v[0], v[1], v[2], v[3], v[4], v[5]], &ctm);
                }
            }
            "BI" => out.push((i, ctm)),
            _ => {}
        }
    }
    out
}

/// Take the parts of a drawing that lie under the box out of it (text turned
/// into outlines is one drawing with a part per letter). Returns (something
/// removed, a complex part is still partly under the box).
fn cut_path(p: &PathObj, ops: &[Operation], rect: &[f64; 4], repl: &mut HashMap<usize, Vec<Operation>>) -> (bool, bool) {
    if inside(&p.bbox, rect) {
        path_delete(p, ops, repl);
        return (true, false);
    }
    // Parts: from one m / re to the next.
    let mut parts: Vec<(Vec<usize>, [f64; 4])> = vec![];
    for i in p.start..p.op {
        let v: Vec<f64> = ops[i].operands.iter().filter_map(|o| o.as_float().ok().map(|f| f as f64)).collect();
        let pts: Vec<(f64, f64)> = match ops[i].operator.as_str() {
            "re" if v.len() == 4 => vec![(v[0], v[1]), (v[0] + v[2], v[1]), (v[0], v[1] + v[3]), (v[0] + v[2], v[1] + v[3])],
            "m" | "l" | "c" | "v" | "y" => v.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], c[1])).collect(),
            "h" => vec![],
            _ => continue,
        };
        if matches!(ops[i].operator.as_str(), "m" | "re") || parts.is_empty() {
            parts.push((vec![], [f64::MAX, f64::MAX, f64::MIN, f64::MIN]));
        }
        let (idx, b) = parts.last_mut().unwrap();
        idx.push(i);
        for (x, y) in pts {
            let (x, y) = apply(&p.ctm, x, y);
            *b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
    }
    let many = parts.len() > 3;
    let (mut gone, mut left) = (0, false);
    for (idx, b) in &parts {
        let letter = many && b[2] - b[0] <= 72.0 && b[3] - b[1] <= 72.0;
        if inside(b, rect) || (letter && intersects(b, rect)) {
            for i in idx {
                repl.insert(*i, vec![]);
            }
            gone += 1;
        } else if intersects(b, rect) && idx.len() > 8 {
            left = true;
        }
    }
    if gone == parts.len() && gone > 0 {
        path_delete(p, ops, repl);
    }
    (gone > 0, left)
}

/// Marked content around the changed ops: drop its hidden texts, collect its MCIDs.
fn clean_marks(doc: &PdfDoc, sc: &Scope, e: &mut Edits, mcids: &mut BTreeSet<i64>) {
    let props = sub_dict(doc, &sc.resources, b"Properties");
    let (mut open, mut hit): (Vec<usize>, BTreeSet<usize>) = (vec![], BTreeSet::new());
    for (i, op) in sc.ops.iter().enumerate() {
        match op.operator.as_str() {
            "BDC" | "BMC" => open.push(i),
            "EMC" => {
                open.pop();
            }
            _ => {}
        }
        if e.repl.contains_key(&i) {
            hit.extend(open.iter());
        }
    }
    for i in hit {
        let op = &sc.ops[i];
        let d = match op.operands.get(1) {
            Some(Object::Dictionary(d)) => Some(d.clone()),
            Some(Object::Name(n)) => props.get(n).ok().and_then(|o| dict_of(doc, o)),
            _ => None,
        };
        let Some(mut d) = d else { continue };
        if let Ok(Object::Integer(m)) = d.get(b"MCID") {
            mcids.insert(*m);
        }
        if HIDDEN_TEXT.iter().any(|k| d.has(k)) {
            for k in HIDDEN_TEXT {
                d.remove(k);
            }
            e.repl.insert(i, vec![Operation::new("BDC", vec![op.operands[0].clone(), Object::Dictionary(d)])]);
        }
    }
}

/// Drop XObjects and marked-content properties that `used` no longer names.
fn trim_resources(doc: &PdfDoc, res: &lopdf::Dictionary, used: &HashSet<Vec<u8>>) -> lopdf::Dictionary {
    let mut res = res.clone();
    for key in [&b"XObject"[..], b"Properties"] {
        if res.has(key) {
            let mut d = sub_dict(doc, &res, key);
            let unused: Vec<Vec<u8>> = d.iter().map(|(k, _)| k.clone()).filter(|k| !used.contains(k)).collect();
            for k in unused {
                d.remove(&k);
            }
            res.set(key, Object::Dictionary(d));
        }
    }
    res
}

fn names_used(ops: &[Operation]) -> impl Iterator<Item = Vec<u8>> + '_ {
    ops.iter().filter(|o| matches!(o.operator.as_str(), "Do" | "BDC" | "DP")).filter_map(|o| match o.operands.last() {
        Some(Object::Name(n)) => Some(n.clone()),
        _ => None,
    })
}

/// The page and the group copies made by this redaction still name the old
/// images and groups in their resources: take those names out.
fn trim_all(doc: &mut PdfDoc, page_no: u32, first_new: u32) -> Result<(), EngineError> {
    let pc = load(doc, page_no)?;
    let all = scopes(doc, &pc);
    for sc in &all {
        let new = sc.form.is_none_or(|id| id.0 >= first_new);
        if !new || !sc.own_resources {
            continue;
        }
        let mut used: HashSet<Vec<u8>> = names_used(&sc.ops).collect();
        // Groups without resources of their own use these.
        for kid in all.iter().filter(|k| !k.own_resources && k.chain.len() > sc.chain.len() && k.chain.starts_with(&sc.chain)) {
            used.extend(names_used(&kid.ops));
        }
        let res = Object::Dictionary(trim_resources(doc, &sc.resources, &used));
        match sc.form {
            None => {
                let mut p = doc.get_object(pc.page)?.as_dict()?.clone();
                p.set("Resources", res);
                doc.objects.insert(pc.page, Object::Dictionary(p));
            }
            Some(id) => {
                if let Ok(s) = doc.get_object_mut(id).and_then(Object::as_stream_mut) {
                    s.dict.set("Resources", res);
                }
            }
        }
    }
    Ok(())
}

/// Take a widget's field out of the form, and parents left without children.
fn remove_field(doc: &mut PdfDoc, log: &mut Journal, widget: ObjectId) {
    let Ok(root) = doc.trailer.get(b"Root").and_then(Object::as_reference) else { return };
    let Some(mut cat) = doc.get_object(root).ok().and_then(|o| o.as_dict().ok()).cloned() else { return };
    let Some(mut form) = cat.get(b"AcroForm").ok().and_then(|o| dict_of(doc, o)) else { return };
    let mut gone = vec![widget];
    let mut id = widget;
    for _ in 0..64 {
        let parent = doc.get_object(id).ok().and_then(|o| o.as_dict().ok()).and_then(|d| d.get(b"Parent").ok()).and_then(|o| o.as_reference().ok());
        let Some(pid) = parent else { break };
        let Some(mut pd) = doc.get_object(pid).ok().and_then(|o| o.as_dict().ok()).cloned() else { break };
        let kids: Vec<Object> = pd.get(b"Kids").map(|k| array_of(doc, k)).unwrap_or_default().into_iter().filter(|k| k.as_reference().map(|r| r != id).unwrap_or(true)).collect();
        if !kids.is_empty() {
            pd.set("Kids", kids);
            put(doc, log, pid, Object::Dictionary(pd));
            break;
        }
        gone.push(pid);
        id = pid;
    }
    for key in [&b"Fields"[..], b"CO"] {
        if let Ok(a) = form.get(key) {
            let kept: Vec<Object> = array_of(doc, a).into_iter().filter(|o| o.as_reference().map(|r| !gone.contains(&r)).unwrap_or(true)).collect();
            form.set(key, kept);
        }
    }
    // The XML copy of the form repeats the values.
    form.remove(b"XFA");
    match cat.get(b"AcroForm") {
        Ok(Object::Reference(f)) => {
            let f = *f;
            put(doc, log, f, Object::Dictionary(form));
        }
        _ => {
            cat.set("AcroForm", Object::Dictionary(form));
            put(doc, log, root, Object::Dictionary(cat));
        }
    }
    for g in gone {
        put(doc, log, g, Object::Dictionary(Default::default()));
    }
}

/// Remove annotations touching the box, with their pop-ups, replies and field values.
fn remove_annots(doc: &mut PdfDoc, log: &mut Journal, page: ObjectId, rect: &[f64; 4]) -> Result<(usize, Vec<ObjectId>), EngineError> {
    let annots = crate::annots::annots_of(doc, doc.get_object(page)?.as_dict()?);
    let info: Vec<(Option<ObjectId>, lopdf::Dictionary)> = annots.iter().map(|a| (a.as_reference().ok(), dict_of(doc, a).unwrap_or_default())).collect();
    let is = |d: &lopdf::Dictionary, n: &[u8]| d.get(b"Subtype").and_then(Object::as_name).ok() == Some(n);
    let mut out: Vec<bool> = info
        .iter()
        .map(|(_, d)| {
            let v: Vec<f64> = d.get(b"Rect").map(|a| array_of(doc, a)).unwrap_or_default().iter().filter_map(|o| o.as_float().ok().map(|f| f as f64)).collect();
            !is(d, b"Popup") && v.len() == 4 && intersects(&norm([v[0], v[1], v[2], v[3]]), rect)
        })
        .collect();
    let hits = out.iter().filter(|x| **x).count();
    if hits == 0 {
        return Ok((0, vec![]));
    }
    // Pop-ups and replies of a removed annotation (and replies to replies).
    loop {
        let ids: Vec<ObjectId> = info.iter().zip(&out).filter(|(_, x)| **x).filter_map(|((id, _), _)| *id).collect();
        let mut more = false;
        for (k, (_, d)) in info.iter().enumerate() {
            let to = |key: &[u8]| d.get(key).ok().and_then(|o| o.as_reference().ok()).is_some_and(|r| ids.contains(&r));
            if !out[k] && (to(b"IRT") || (is(d, b"Popup") && to(b"Parent"))) {
                out[k] = true;
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    let mut gone = vec![];
    for ((id, d), _) in info.iter().zip(&out).filter(|(_, x)| **x) {
        gone.extend(id);
        gone.extend(d.get(b"Popup").ok().and_then(|o| o.as_reference().ok()));
        if let (Some(id), true) = (id, is(d, b"Widget")) {
            remove_field(doc, log, *id);
        }
    }
    let kept: Vec<Object> = annots.into_iter().zip(&out).filter(|(_, x)| !**x).map(|(a, _)| a).collect();
    crate::annots::set_annots(doc, page, kept)?;
    // Whatever else still points at them finds nothing.
    for id in &gone {
        put(doc, log, *id, Object::Dictionary(Default::default()));
    }
    Ok((hits, gone))
}

/// The document's structure (for screen readers) repeats texts too: drop them
/// from every element holding something removed, and from its parents.
fn clean_structure(doc: &mut PdfDoc, log: &mut Journal, page: ObjectId, mcids: &BTreeSet<i64>, annots: &[ObjectId]) {
    let parent = |doc: &PdfDoc, id: ObjectId| doc.get_object(id).ok()?.as_dict().ok()?.get(b"P").ok()?.as_reference().ok();
    let own_page = |d: &lopdf::Dictionary| d.get(b"Pg").ok().and_then(|o| o.as_reference().ok());
    let mut hit: BTreeSet<ObjectId> = BTreeSet::new();
    for (id, o) in &doc.objects {
        let Ok(d) = o.as_dict() else { continue };
        let Ok(k) = d.get(b"K") else { continue };
        if !d.has(b"S") {
            continue;
        }
        let mut pg = own_page(d);
        let mut up = parent(doc, *id);
        for _ in 0..64 {
            let (None, Some(u)) = (pg, up) else { break };
            pg = doc.get_object(u).ok().and_then(|o| o.as_dict().ok()).and_then(own_page);
            up = parent(doc, u);
        }
        let kids = match k {
            Object::Array(a) => a.clone(),
            Object::Reference(r) => match doc.get_object(*r) {
                Ok(Object::Array(a)) => a.clone(),
                _ => vec![k.clone()],
            },
            _ => vec![k.clone()],
        };
        let touched = kids.iter().any(|k| match k {
            Object::Integer(m) => pg == Some(page) && mcids.contains(m),
            k => dict_of(doc, k).is_some_and(|m| {
                let on = own_page(&m).or(pg) == Some(page);
                (on && !m.has(b"S") && m.get(b"MCID").ok().and_then(|v| v.as_i64().ok()).is_some_and(|v| mcids.contains(&v)))
                    || m.get(b"Obj").ok().and_then(|o| o.as_reference().ok()).is_some_and(|r| annots.contains(&r))
            }),
        });
        let mut at = touched.then_some(*id);
        for _ in 0..64 {
            let Some(a) = at else { break };
            hit.insert(a);
            at = parent(doc, a);
        }
    }
    for id in hit {
        let Some(mut d) = doc.get_object(id).ok().and_then(|o| o.as_dict().ok()).cloned() else { continue };
        if HIDDEN_TEXT.iter().any(|k| d.has(k)) {
            for k in HIDDEN_TEXT {
                d.remove(k);
            }
            put(doc, log, id, Object::Dictionary(d));
        }
    }
}

/// TRUE redaction of `rect` (user space) on a page. The journal lists the
/// objects changed in place besides the page dictionary, for undo.
pub fn redact(doc: &mut PdfDoc, page_no: u32, rect: [f64; 4]) -> Result<(RedactReport, Journal), EngineError> {
    let rect = norm(rect);
    if rect[2] - rect[0] < 1.0 || rect[3] - rect[1] < 1.0 {
        return Err(crate::err!(ErrorCode::ValidationFailed, "drag a larger area to redact"));
    }
    let pc = load(doc, page_no)?;
    // Content that can't be unpacked would look like a page with nothing on it.
    if doc.get_page_contents(pc.page).iter().any(|id| !doc.get_object(*id).and_then(Object::as_stream).is_ok_and(|s| s.decompressed_content().is_ok())) {
        return Err(crate::err!(ErrorCode::Unsupported, "nothing was redacted: this page's content can't be read. Print the page to a new PDF and redact that"));
    }
    let all = scopes(doc, &pc);
    let mut report = RedactReport { signed: !crate::sign::list_signatures(doc).is_empty(), ..Default::default() };
    let mut edits: BTreeMap<Vec<usize>, Edits> = BTreeMap::new();
    let mut mcids = BTreeSet::new();
    let mut new_images: Vec<(Vec<usize>, usize, Stream)> = vec![];

    // Everything that can fail comes first: a refusal leaves the document as it was.
    for sc in &all {
        let mut e = Edits::default();
        let known: HashSet<usize> = sc.parsed.shows.iter().map(|s| s.op).collect();
        if sc.ops.iter().enumerate().any(|(i, o)| matches!(o.operator.as_str(), "Tj" | "TJ" | "'" | "\"") && !known.contains(&i)) {
            return Err(crate::err!(ErrorCode::Unsupported, "nothing was redacted: this page has text in a missing font, whose place can't be worked out. Print the page to a new PDF and redact that"));
        }
        if sc.parsed.shows.iter().any(|s| !s.items.is_empty() && !sc.fonts.get(&s.font).is_some_and(|f| f.measurable)) {
            return Err(crate::err!(ErrorCode::Unsupported, "nothing was redacted: this page has text in a font whose letters can't be placed exactly. Print the page to a new PDF and redact that"));
        }
        for s in &sc.parsed.shows {
            let font = &sc.fonts[&s.font];
            let hit = |it: &Item| match it {
                Item::Glyph { x, adv, .. } => intersects(&glyph_area(s, font, *x, *adv), &rect),
                Item::Kern(_) => false,
            };
            if s.items.iter().any(&hit) {
                let (mut arr, removed) = filtered_array(s, |it| !hit(it));
                while matches!(arr.last(), Some(Object::Real(_))) && placed_anew(&sc.ops, s.op) {
                    arr.pop();
                }
                report.glyphs_removed += removed;
                e.repl.insert(s.op, as_tj(&sc.ops[s.op], arr));
            }
        }
        for p in &sc.parsed.paths {
            if intersects(&p.bbox, &rect) {
                let (gone, left) = cut_path(p, &sc.ops, &rect, &mut e.repl);
                report.drawings_removed += gone as usize;
                report.drawings_covered += left as usize;
            }
        }
        for (i, m) in inline_images(&sc.ops, sc.ctm0) {
            if intersects(&bbox(&m, 0.0, 0.0, 1.0, 1.0), &rect) {
                e.repl.insert(i, vec![]);
                report.images_removed += 1;
            }
        }
        let xo = sub_dict(doc, &sc.resources, b"XObject");
        for d in &sc.parsed.draws {
            let Some(s) = xo.get(&d.name).ok().and_then(|o| o.as_reference().ok()).and_then(|id| doc.get_object(id).ok()).and_then(|o| o.as_stream().ok()) else { continue };
            if s.dict.get(b"Subtype").and_then(Object::as_name).ok() != Some(b"Image".as_slice()) {
                let mut chain = sc.chain.clone();
                chain.push(d.op);
                if !all.iter().any(|k| k.chain == chain) {
                    return Err(crate::err!(ErrorCode::Unsupported, "nothing was redacted: this page has a grouped drawing that can't be read. Print the page to a new PDF and redact that"));
                }
                continue;
            }
            let b = bbox(&d.ctm, 0.0, 0.0, 1.0, 1.0);
            if !intersects(&b, &rect) {
                continue;
            }
            if inside(&b, &rect) {
                e.repl.insert(d.op, vec![]);
                report.images_removed += 1;
            } else {
                let Some(img) = crate::images::black_out(doc, s, &d.ctm, &rect) else {
                    return Err(crate::err!(
                        ErrorCode::Unsupported,
                        "nothing was redacted: a picture under the box is stored in a format that can't be partly blacked out. Drag the box over the whole picture, or print the page to a new PDF and redact that"
                    ));
                };
                new_images.push((sc.chain.clone(), d.op, img));
                report.images_covered += 1;
            }
        }
        if !e.repl.is_empty() || new_images.iter().any(|(c, ..)| *c == sc.chain) {
            edits.insert(sc.chain.clone(), e);
        }
    }

    let mark = Object::String(crate::docops::random_bytes::<16>()?.to_vec(), StringFormat::Hexadecimal);

    let first_new = doc.max_id + 1;
    for (n, (chain, op, img)) in new_images.into_iter().enumerate() {
        let sc = all.iter().find(|s| s.chain == chain).expect("scope");
        let taken = sub_dict(doc, &sc.resources, b"XObject");
        // A soft mask was put into the stream's dictionary as is: make it an object.
        let mut img = img;
        for key in [&b"SMask"[..], b"Mask"] {
            if let Ok(Object::Stream(m)) = img.dict.get(key).cloned() {
                let id = doc.add_object(m);
                img.dict.set(key, Object::Reference(id));
            }
        }
        let id = doc.add_object(img);
        let name = (n + 1..).map(|k| format!("StRd{k}").into_bytes()).find(|k| taken.get(k).is_err()).unwrap();
        let e = edits.entry(chain).or_default();
        let name = if e.xobjects.iter().any(|(k, _)| *k == name) { format!("StRdx{}", id.0).into_bytes() } else { name };
        e.repl.insert(op, vec![Operation::new("Do", vec![Object::Name(name.clone())])]);
        e.xobjects.push((name, id));
    }
    for sc in &all {
        if let Some(e) = edits.get_mut(&sc.chain) {
            clean_marks(doc, sc, e, &mut mcids);
        }
    }
    if !edits.is_empty() {
        write_edits(doc, &pc, &all, edits)?;
        trim_all(doc, page_no, first_new)?;
    }
    let mut log: Journal = vec![];
    let (n, gone) = remove_annots(doc, &mut log, pc.page, &rect)?;
    report.annotations_removed = n;
    clean_structure(doc, &mut log, pc.page, &mcids, &gone);

    // Small previews and private editor data of the page show the old content.
    let mut p = doc.get_object(pc.page)?.as_dict()?.clone();
    for k in [&b"Thumb"[..], b"PieceInfo", b"Metadata"] {
        p.remove(k);
    }
    let mut marks = p.get(MARK).map(|m| array_of(doc, m)).unwrap_or_default();
    marks.push(mark);
    p.set(MARK, marks);
    doc.objects.insert(pc.page, Object::Dictionary(p));

    crate::docops::append_to_page(
        doc,
        pc.page,
        vec![
            Operation::new("q", vec![]),
            Operation::new("g", vec![0.into()]),
            Operation::new("re", vec![r(rect[0]), r(rect[1]), r(rect[2] - rect[0]), r(rect[3] - rect[1])]),
            Operation::new("f", vec![]),
            Operation::new("Q", vec![]),
        ],
        vec![],
        vec![],
    )?;
    Ok((report, log))
}
