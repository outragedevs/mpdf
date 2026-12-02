//! Just enough of an XFA form's datasets packet to tell which AcroForm fields show something else
//! than the form's XFA data: the leaf values under `xfa:data`, by element path. Nothing here is
//! written back, laid out or run; the template is not read. A field is matched to the data the
//! way a static form names its fields after the data (`form1[0].page1[0].name[0]` is the first
//! `name` in the first `page1` in the first `form1`); a field bound otherwise is not matched.

use std::collections::HashMap;

use pdfcraft_cos::{Document, Object};

/// Most decoded bytes of the datasets packet read.
const MAX_DATASETS_BYTES: usize = 16 << 20;
/// Deepest element nesting followed.
const MAX_DEPTH: usize = 64;
/// Most leaf values kept.
const MAX_VALUES: usize = 100_000;
/// Most fields compared.
const MAX_FIELDS: usize = 100_000;

/// A path of `(element name, index among same-named siblings)` from the data root down.
type Path = Vec<(String, usize)>;

/// The decoded bytes of the packet named `datasets`, or of a single XML Data Package stream.
fn datasets_bytes(doc: &Document) -> Option<Vec<u8>> {
    let catalog = doc.get(doc.root()?);
    let acro = doc.resolve(catalog.as_dict()?.get(b"AcroForm")?);
    let xfa = acro.as_dict()?.get(b"XFA")?.clone();
    let decoded = |o: &Object| match &*doc.resolve(o) {
        Object::Stream(s) => s.decoded_within(MAX_DATASETS_BYTES).ok(),
        _ => None,
    };
    match &*doc.resolve(&xfa) {
        Object::Array(items) => items
            .chunks(2)
            .find(|pair| pair.first().and_then(Object::as_string).is_some_and(|n| n.to_text() == "datasets"))
            .and_then(|pair| pair.get(1))
            .and_then(decoded),
        Object::Stream(_) => decoded(&xfa),
        _ => None,
    }
}

/// `bytes` as text: UTF-16 by a byte order mark or by how `<` is written, else UTF-8 (lossy).
fn text_of(bytes: &[u8]) -> String {
    let utf16 = |b: &[u8], from: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| from(*c)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [b'<', 0, ..] => utf16(bytes, u16::from_le_bytes),
        [0, b'<', ..] => utf16(bytes, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// `s` with the predefined and numeric character references replaced.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(rest.get(..at).unwrap_or_default());
        rest = rest.get(at..).unwrap_or_default();
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = rest.get(1..).unwrap_or_default();
            continue;
        };
        let name = rest.get(1..end).unwrap_or_default();
        let c = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix("#x")
                .map(|h| u32::from_str_radix(h, 16).ok())
                .unwrap_or_else(|| name.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match c {
            Some(c) => out.push(c),
            None => out.push_str(rest.get(..=end).unwrap_or_default()),
        }
        rest = rest.get(end + 1..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// The local part of a tag name (`xfa:data` → `data`).
fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The leaf values under the datasets packet's `data` element, by path from its children down.
/// A scan of the tags, not a full XML parser: comments, CDATA, processing instructions and the
/// DOCTYPE are skipped; what is not well formed ends the scan with what it found.
fn data_values(text: &str) -> HashMap<Path, String> {
    let mut out = HashMap::new();
    // The open elements: name, children seen by name, text, and whether it has element children.
    struct Open {
        name: String,
        seen: HashMap<String, usize>,
        text: String,
        parent_of_elements: bool,
    }
    let mut stack: Vec<Open> = Vec::new();
    // Where the data element sits in the stack, once it is open.
    let mut data_at: Option<usize> = None;
    let mut path: Path = Vec::new();
    let mut rest = text;
    while let Some(lt) = rest.find('<') {
        if let Some(top) = stack.last_mut() {
            top.text.push_str(rest.get(..lt).unwrap_or_default());
        }
        rest = rest.get(lt..).unwrap_or_default();
        let skip = |rest: &str, close: &str| rest.find(close).map(|e| e + close.len());
        if rest.starts_with("<!--") {
            let Some(e) = skip(rest, "-->") else { break };
            rest = rest.get(e..).unwrap_or_default();
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let Some(e) = rest.find("]]>") else { break };
            if let Some(top) = stack.last_mut() {
                top.text.push_str(rest.get(9..e).unwrap_or_default());
            }
            rest = rest.get(e + 3..).unwrap_or_default();
            continue;
        }
        if rest.starts_with("<?") || rest.starts_with("<!") {
            let Some(e) = skip(rest, ">") else { break };
            rest = rest.get(e..).unwrap_or_default();
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        let tag = rest.get(1..gt).unwrap_or_default();
        rest = rest.get(gt + 1..).unwrap_or_default();
        if let Some(name) = tag.strip_prefix('/') {
            let Some(open) = stack.pop() else { break };
            if local(name.trim()) != local(&open.name) {
                break;
            }
            match data_at {
                Some(at) if stack.len() >= at => {
                    if !open.parent_of_elements && out.len() < MAX_VALUES {
                        out.insert(path.clone(), unescape(&open.text));
                    }
                    path.pop();
                }
                Some(at) if stack.len() + 1 == at => data_at = None,
                _ => {}
            }
            continue;
        }
        let closes_itself = tag.trim_end().ends_with('/');
        let name = tag.trim_end_matches('/').split(|c: char| c.is_whitespace()).next().unwrap_or_default().to_string();
        if stack.len() >= MAX_DEPTH {
            break;
        }
        let index = match stack.last_mut() {
            Some(parent) => {
                parent.parent_of_elements = true;
                let n = parent.seen.entry(local(&name).to_string()).or_insert(0);
                let index = *n;
                *n += 1;
                index
            }
            None => 0,
        };
        let inside_data = data_at.is_some_and(|at| stack.len() >= at);
        let opens_data = data_at.is_none() && local(&name) == "data" && stack.last().is_some_and(|p| local(&p.name) == "datasets");
        if inside_data {
            path.push((local(&name).to_string(), index));
            if closes_itself {
                if out.len() < MAX_VALUES {
                    out.insert(path.clone(), String::new());
                }
                path.pop();
                continue;
            }
        }
        if closes_itself {
            continue;
        }
        stack.push(Open { name, seen: HashMap::new(), text: String::new(), parent_of_elements: false });
        if opens_data {
            data_at = Some(stack.len());
        }
    }
    out
}

/// The data path a field's full name names: each step with its `[n]` index (0 when it has none).
fn path_of(full_name: &str) -> Path {
    full_name
        .split('.')
        .map(|step| match step.strip_suffix(']').and_then(|s| s.rsplit_once('[')) {
            Some((name, n)) => (name.to_string(), n.parse().unwrap_or(0)),
            None => (step.to_string(), 0),
        })
        .collect()
}

/// The text and choice fields whose value is not what the form's XFA data holds for them, by
/// name, when the data holds a value for them at all. Check boxes and radio buttons are left out:
/// their on states need the template to compare. Empty without XFA data.
pub fn differing_values(doc: &Document) -> Vec<String> {
    let Some(bytes) = datasets_bytes(doc) else { return Vec::new() };
    let values = data_values(&text_of(&bytes));
    if values.is_empty() {
        return Vec::new();
    }
    crate::fields(doc)
        .into_iter()
        .take(MAX_FIELDS)
        .filter(|f| matches!(f.kind, crate::FieldKind::Text | crate::FieldKind::Combo | crate::FieldKind::List))
        .filter(|f| {
            values.get(&path_of(&f.name)).is_some_and(|data| {
                let data = data.trim();
                !data.is_empty() && f.value.join("\n").trim() != data
            })
        })
        .map(|f| f.name)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_values_are_read_by_path_under_the_data_element() {
        let text = "<?xml version=\"1.0\"?><xfa:datasets xmlns:xfa=\"x\"><xfa:data><form1><page1><name>Ada &amp; Co</name><name/><!-- c --><notes><![CDATA[a<b]]></notes></page1><page1><name>Bo</name></page1></form1></xfa:data><other><name>no</name></other></xfa:datasets>";
        let v = data_values(text);
        let p = |steps: &[(&str, usize)]| steps.iter().map(|(n, i)| (n.to_string(), *i)).collect::<Path>();
        assert_eq!(v.get(&p(&[("form1", 0), ("page1", 0), ("name", 0)])).map(String::as_str), Some("Ada & Co"));
        assert_eq!(v.get(&p(&[("form1", 0), ("page1", 0), ("name", 1)])).map(String::as_str), Some(""));
        assert_eq!(v.get(&p(&[("form1", 0), ("page1", 0), ("notes", 0)])).map(String::as_str), Some("a<b"));
        assert_eq!(v.get(&p(&[("form1", 0), ("page1", 1), ("name", 0)])).map(String::as_str), Some("Bo"));
        assert_eq!(v.len(), 4, "nothing outside the data element: {v:?}");
    }

    #[test]
    fn hostile_data_ends_the_scan_without_panicking() {
        for text in [
            "<xfa:datasets><xfa:data><a><b></a>",
            "<xfa:datasets><xfa:data>&#xFFFFFFFF;<a>&#99999999;</a>",
            "<",
            "<!--",
            "<![CDATA[",
            &"<x>".repeat(10_000),
        ] {
            let _ = data_values(text);
        }
        assert_eq!(unescape("a &bogus; &#x41; &#66; &"), "a &bogus; A B &");
    }

    #[test]
    fn field_names_give_their_data_paths() {
        assert_eq!(path_of("form1[0].page1[2].name"), vec![("form1".into(), 0), ("page1".into(), 2), ("name".into(), 0)]);
    }

    #[test]
    fn utf16_packets_are_read() {
        let le: Vec<u8> = [0xFF, 0xFE].into_iter().chain("<a>é</a>".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(text_of(&le), "<a>é</a>");
        let be: Vec<u8> = "<a/>".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(text_of(&be), "<a/>");
    }
}
