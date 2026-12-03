//! What a viewer draws for a form field widget when it makes the widget's look itself: whether
//! it does ([`button_look_made`]) and its frame, from `/MK` and `/BS` (ISO 32000-2 Table 192,
//! §12.5.4). The form appearances and flattening read these rules from here, so they agree on
//! what is visible.

use pdfcraft_cos::{Dict, Document, Object};

/// A colour of a widget's `/MK` (`key` is `BG` or `BC`), as its components: 1 (gray), 3 (RGB) or
/// 4 (CMYK) numbers. With four entries one that is not a number counts as 0; otherwise those
/// that are not numbers are left out. Anything else is no colour.
pub fn mk_colour(doc: &Document, mk: Option<&Dict>, key: &[u8]) -> Option<Vec<f64>> {
    let a = doc.resolve(mk?.get(key)?);
    let a = a.as_array()?;
    let v: Vec<f64> = if a.len() == 4 {
        a.iter().map(|x| doc.resolve(x).as_f64().unwrap_or(0.0)).collect()
    } else {
        a.iter().filter_map(|x| doc.resolve(x).as_f64()).collect()
    };
    matches!(v.len(), 1 | 3 | 4).then_some(v)
}

/// The width a widget's border is drawn with: `/BS /W`, else 1 point (`/Border` is not read).
/// Never below 0: `f64::max` turns NaN into 0, as it does a negative width.
pub fn border_width(doc: &Document, widget: &Dict) -> f64 {
    let bs = widget.get(b"BS").map(|b| doc.resolve(b)).and_then(|b| b.as_dict().cloned());
    bs.as_ref().and_then(|b| b.get(b"W")).and_then(|x| doc.resolve(x).as_f64()).unwrap_or(1.0).max(0.0)
}

/// Whether a widget's `/AP /N` is one appearance stream: a viewer shows it whatever the widget's
/// state (§12.5.5), `/AS` or none.
pub fn single_look(doc: &Document, widget: &Dict) -> bool {
    let normal = widget.get(b"AP").and_then(|ap| doc.resolve(ap).as_dict().and_then(|ap| ap.get(b"N").map(|n| doc.resolve(n))));
    matches!(normal.as_deref(), Some(Object::Stream(_)))
}

/// Whether a viewer makes a check box's or radio button's look in `state` itself instead of
/// showing a stored one (§12.7.5.2.3): with `need` (the form's `/NeedAppearances`) whenever the
/// widget describes its look in `/MK`; otherwise unless its `/AP /N` is one appearance stream, or
/// a state dictionary that has a stream for `state`, or any state dictionary in the Off state
/// (an Off state may go without a look: the viewer then shows nothing).
pub fn button_look_made(doc: &Document, widget: &Dict, state: &[u8], need: bool) -> bool {
    if need && widget.get(b"MK").is_some_and(|mk| doc.resolve(mk).as_dict().is_some()) {
        return true;
    }
    if single_look(doc, widget) {
        return false;
    }
    let normal = widget.get(b"AP").and_then(|ap| doc.resolve(ap).as_dict().and_then(|ap| ap.get(b"N").map(|n| doc.resolve(n))));
    match normal.as_deref() {
        Some(Object::Dict(_)) if state == b"Off" => false,
        Some(Object::Dict(states)) => !states.get(state).is_some_and(|a| matches!(doc.resolve(a).as_ref(), Object::Stream(_))),
        _ => true,
    }
}

/// Whether a viewer draws a frame for a widget it makes the look of: a background colour, or a
/// border colour with a width above 0.
pub fn draws_frame(doc: &Document, widget: &Dict) -> bool {
    let mk = widget.get(b"MK").map(|m| doc.resolve(m)).and_then(|m| m.as_dict().cloned());
    mk_colour(doc, mk.as_ref(), b"BG").is_some() || (mk_colour(doc, mk.as_ref(), b"BC").is_some() && border_width(doc, widget) > 0.0)
}
