//! Whether an edit made for one state of a document means the same in another.
//!
//! An edit names what it is for by a name or a place: a field by its name, a widget, an option, a
//! comment or a picture by its place, a page by its index. All of those can name something else
//! once the document changed, so an edit that waits while it can change (a click's, behind the
//! text the click committed) is looked at again ([`Document::follow_edit`]) against the state it
//! was made for ([`PageRecord`]). One rule: what it is for has to be there still, by the identity
//! of its objects ([`crate::page_record`]); the option picked, by its export value and label. An
//! edit for something that is gone, replaced or can't be told is not made at all.

use std::sync::Arc;

use pdfcraft_cos::{ObjRef, Object};
use pdfcraft_forms::{Field, FieldKind, FieldValue, flags};

use crate::page_record::{PagePlaces, PageRecord};
use crate::{Document, Edit, LinkAction};

/// Where a text that was typed for a field was typed: the field's object (of the fields of one
/// name, the one typed in) and the widget's, as they were in the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypedAt {
    pub field: Option<ObjRef>,
    pub widget: Option<ObjRef>,
}

/// What on its page an edit is for.
enum On {
    /// The page itself: something is put on it.
    Page,
    /// A comment, link or field widget, by its place in the page's `/Annots`.
    Annotation(usize),
    /// Text, a picture or an object, by its place in the page's content.
    Content,
}

/// The page a page's edit is for, and what on it.
fn on_page(edit: &mut Edit) -> Option<(&mut usize, On)> {
    Some(match edit {
        Edit::AddAnnotation(a) => (&mut a.page, On::Page),
        Edit::AddMeasurement(m) => (&mut m.page, On::Page),
        Edit::SetMeasurementScale { page, .. }
        | Edit::AddCustomStamp { page, .. }
        | Edit::AddModel3d { page, .. }
        | Edit::ReplaceText { page, .. }
        | Edit::AddField { page, .. }
        | Edit::PrepareText { page, .. }
        | Edit::AddText { page, .. }
        | Edit::AddImage { page, .. }
        | Edit::PasteObjects { page, .. }
        | Edit::RegisterTextFont { page, .. }
        | Edit::AddLink { page, .. }
        | Edit::PasteComments { page, .. } => (page, On::Page),
        Edit::DeleteAnnotation { page, index }
        | Edit::SetAnnotationContents { page, index, .. }
        | Edit::ReplyToAnnotation { page, index, .. }
        | Edit::SetAnnotationStatus { page, index, .. }
        | Edit::EraseInk { page, index, .. }
        | Edit::MarkAnnotation { page, index, .. }
        | Edit::LockAnnotation { page, index, .. }
        | Edit::MoveAnnotation { page, index, .. }
        | Edit::ReshapeAnnotation { page, index, .. }
        | Edit::SetAnnotationPopup { page, index, .. }
        | Edit::ResizeAnnotation { page, index, .. }
        | Edit::StyleAnnotation { page, index, .. }
        | Edit::FillAnnotation { page, index, .. }
        | Edit::PartOpacity { page, index, .. }
        | Edit::FontSizeAnnotation { page, index, .. }
        | Edit::BorderColorAnnotation { page, index, .. }
        | Edit::BorderShapeAnnotation { page, index, .. }
        | Edit::SetAnnotationInfo { page, index, .. }
        | Edit::SetLink { page, index, .. }
        | Edit::DeleteLink { page, index } => {
            let at = *index;
            (page, On::Annotation(at))
        }
        Edit::EditTextLine { page, .. }
        | Edit::EditTextBlock { page, .. }
        | Edit::EditPageImage { page, .. }
        | Edit::MoveObjects { page, .. }
        | Edit::DeleteObjects { page, .. }
        | Edit::UpdateContent { page, .. }
        | Edit::DeleteContent { page, .. }
        | Edit::ReplaceImage { page, .. } => (page, On::Content),
        _ => return None,
    })
}

/// Whether an edit of a field or a link also names pages by their places.
fn names_other_pages(edit: &Edit) -> bool {
    matches!(
        edit,
        Edit::DuplicateField { .. }
            | Edit::AddLink { action: LinkAction::Page { .. }, .. }
            | Edit::SetLink { action: Some(LinkAction::Page { .. }), .. }
    )
}

/// The annotation index of an edit that [`on_page`] gives one.
fn annotation_index(edit: &mut Edit) -> Option<&mut usize> {
    match edit {
        Edit::DeleteAnnotation { index, .. }
        | Edit::SetAnnotationContents { index, .. }
        | Edit::ReplyToAnnotation { index, .. }
        | Edit::SetAnnotationStatus { index, .. }
        | Edit::EraseInk { index, .. }
        | Edit::MarkAnnotation { index, .. }
        | Edit::LockAnnotation { index, .. }
        | Edit::MoveAnnotation { index, .. }
        | Edit::ReshapeAnnotation { index, .. }
        | Edit::SetAnnotationPopup { index, .. }
        | Edit::ResizeAnnotation { index, .. }
        | Edit::StyleAnnotation { index, .. }
        | Edit::FillAnnotation { index, .. }
        | Edit::PartOpacity { index, .. }
        | Edit::FontSizeAnnotation { index, .. }
        | Edit::BorderColorAnnotation { index, .. }
        | Edit::BorderShapeAnnotation { index, .. }
        | Edit::SetAnnotationInfo { index, .. }
        | Edit::SetLink { index, .. }
        | Edit::DeleteLink { index, .. } => Some(index),
        _ => None,
    }
}

/// The fields an edit of the form names, and whether it names places among their widgets or
/// makes something of them; `None` for an edit that names no field.
fn named_fields(edit: &Edit) -> Option<(Vec<&str>, bool)> {
    Some(match edit {
        Edit::SetFieldValue { name, .. }
        | Edit::SetFieldProps { name, .. }
        | Edit::SetFieldImage { name, .. }
        | Edit::SetFieldImageTarget { name, .. }
        | Edit::DeleteField { name }
        | Edit::DeleteWidget { name, .. }
        | Edit::DuplicateField { name, .. }
        | Edit::SetFieldScript { name, .. }
        | Edit::MoveInTabOrder { name, .. } => (vec![name], true),
        // The form as a whole, whatever fields it has.
        Edit::ResetForm { names: None } => (Vec::new(), false),
        Edit::ResetForm { names: Some(names) } | Edit::SetCalculationOrder { names } => (names.iter().map(String::as_str).collect(), false),
        Edit::ApplyScriptChanges { changes } => (changes.iter().map(|c| c.name.as_str()).collect(), false),
        _ => return None,
    })
}

/// The entries of the `/Annots` of page `page` of `graph`.
fn annots(graph: &pdfcraft_cos::Document, page: ObjRef) -> Vec<Object> {
    let page = graph.get(page);
    let list = page.as_dict().and_then(|d| d.get(b"Annots")).map(|o| graph.resolve(o));
    list.and_then(|list| list.as_array().cloned()).unwrap_or_default()
}

/// The streams of the content of page `page` of `graph`.
fn contents(graph: &pdfcraft_cos::Document, page: ObjRef) -> Vec<Arc<Object>> {
    let page = graph.get(page);
    let Some(contents) = page.as_dict().and_then(|d| d.get(b"Contents")).map(|o| graph.resolve(o)) else { return Vec::new() };
    match contents.as_array() {
        Some(list) => list.iter().map(|o| graph.resolve(o)).collect(),
        None => vec![contents],
    }
}

/// Where the option at `at` of `was` is in `now`: the one with its export value and label. Of
/// several that have both, the one that comes as many-eth, when there are as many still.
fn option_now(was: &[(String, String)], now: &[(String, String)], at: usize) -> Option<usize> {
    let option = was.get(at)?;
    let places = |list: &[(String, String)]| -> Vec<usize> { list.iter().enumerate().filter(|(_, o)| *o == option).map(|(i, _)| i).collect() };
    let (before, after) = (places(was), places(now));
    let nth = before.iter().position(|i| *i == at)?;
    (before.len() == after.len()).then(|| after.get(nth).copied()).flatten()
}

/// `value`, picked in or typed into `was`, as it is picked in `now`, which is the same field.
fn value_now(was: &Field, now: &Field, value: FieldValue, typed: bool) -> Option<FieldValue> {
    Some(match value {
        FieldValue::ChoiceIndices(picked) => {
            // Of several, or from several: a change of what was picked there.
            let (had, has) = (was.picked_in_order(), now.picked_in_order());
            let adds = was.has(flags::MULTI_SELECT) && (picked.len() != 1 || had.len() > 1);
            let option = |f: &Field, picked: &[usize]| picked.iter().map(|i| f.options.get(*i).cloned()).collect::<Vec<_>>();
            if adds && option(was, &had) != option(now, &has) {
                return None;
            }
            FieldValue::ChoiceIndices(picked.into_iter().map(|i| option_now(&was.options, &now.options, i)).collect::<Option<_>>()?)
        }
        // An export value is the first option that has it. One that is none is a text of its own.
        FieldValue::Choice(values) if !typed => {
            let first = |f: &Field, value: &str| f.options.iter().find(|(export, _)| export == value).cloned();
            if values.iter().any(|value| first(was, value) != first(now, value)) {
                return None;
            }
            FieldValue::Choice(values)
        }
        value => value,
    })
}

impl PageRecord {
    /// The fields of the document, as they were.
    pub fn form(&self) -> &[Field] {
        &self.form
    }

    fn named<'a, 'n>(&'a self, name: &'n str) -> impl Iterator<Item = &'a Field> + use<'a, 'n> {
        self.form.iter().filter(move |f| f.name == name)
    }
}

impl Document {
    fn named<'a, 'n>(&'a self, name: &'n str) -> impl Iterator<Item = &'a Field> + use<'a, 'n> {
        self.form.iter().filter(move |f| f.name == name)
    }

    /// The object of page `i`; `None` when the objects don't tell which page it is.
    fn object_of_page(&self, i: usize) -> Option<ObjRef> {
        let pages = self.page_objects();
        (pages.len() == self.info.pages.len()).then(|| pages.get(i).copied()).flatten()
    }

    /// Whether object `now` of this document is what object `was` of `before` was.
    fn is_same(&self, before: &PageRecord, was: ObjRef, now: ObjRef) -> bool {
        before.ids.of(was) == self.numbering.now.of(now)
    }

    /// Whether the document is a form laid out from its XFA template. Its pages, fields and
    /// widgets are made again whenever a field changes, and only their names and places stay.
    fn relays(&self, before: &PageRecord) -> bool {
        self.xfa.is_some() && before.xfa
    }

    /// The field of this document that `was`, a field of `before`, is now, under the name it had.
    pub fn field_now<'a>(&'a self, before: &PageRecord, was: &Field) -> Option<&'a Field> {
        if let Some(same) = self.named(&was.name).find(|now| now.kind == was.kind && self.is_same(before, was.obj, now.obj)) {
            return Some(same);
        }
        if !self.relays(before) || before.named(&was.name).count() != 1 {
            return None;
        }
        // The one field of the name.
        let mut now = self.named(&was.name);
        now.next().filter(|f| now.next().is_none() && f.kind == was.kind && f.widgets.len() == was.widgets.len())
    }

    /// The place among the widgets of `now` ([`Document::field_now`] of `was`) of the widget of
    /// `was` at `at`.
    pub fn widget_now(&self, before: &PageRecord, was: &Field, now: &Field, at: usize) -> Option<usize> {
        let widget = was.widgets.get(at)?;
        let same = now.widgets.iter().position(|w| self.is_same(before, widget.obj, w.obj));
        // A field that was its one widget gets the widget as an object of its own when another
        // widget is added: the one with its place and its page.
        let split = || {
            let was_merged = widget.obj == was.obj && self.is_same(before, was.obj, now.obj) && now.widgets.iter().all(|w| w.obj != now.obj);
            let mut placed = now.widgets.iter().enumerate().filter(|(_, w)| w.page == widget.page && w.rect == widget.rect);
            let (i, _) = placed.next().filter(|_| was_merged)?;
            placed.next().is_none().then_some(i)
        };
        same.or_else(split).or_else(|| (self.relays(before) && now.widgets.len() == was.widgets.len()).then_some(at))
    }

    /// Whether a text typed at `at` for the field `name` can still be put into it: its widget is
    /// there. Its copies (fields of its name) share the value.
    pub fn typed_field_now<'a>(&'a self, before: &PageRecord, name: &str, at: TypedAt) -> Option<(&'a Field, Option<usize>)> {
        let was = before.named(name).find(|f| at.field.is_none_or(|obj| f.obj == obj))?;
        let now = self.field_now(before, was)?;
        let widget = match at.widget {
            Some(widget) => Some(self.widget_now(before, was, now, was.widgets.iter().position(|w| w.obj == widget)?)?),
            None => None,
        };
        // A copy of it that has its name by now (on a copied page) shares the value, and takes it.
        Some((now, widget))
    }

    /// Whether the fields called `name` are those that had the name in `before`, in their order;
    /// with `widgets`, each with the widgets it had.
    fn same_named(&self, before: &PageRecord, name: &str, widgets: bool) -> bool {
        let (then, now): (Vec<&Field>, Vec<&Field>) = (before.named(name).collect(), self.named(name).collect());
        let same = |was: &Field, f: &Field| {
            let there = self.field_now(before, was).is_some_and(|now| now.obj == f.obj);
            let same_widget = |(i, w): (usize, &pdfcraft_forms::Widget)| {
                self.widget_now(before, was, f, i) == Some(i) && f.widgets.get(i).is_some_and(|now| now.on_state == w.on_state)
            };
            there && (!widgets || was.widgets.len() == f.widgets.len() && was.widgets.iter().enumerate().all(same_widget))
        };
        !then.is_empty() && then.len() == now.len() && then.iter().zip(&now).all(|(was, f)| same(was, f))
    }

    /// `edit`, made for the document as it was in `before`, for the document as it is now:
    /// what it is for is named as it is named now. `None`: what it is for is gone or is another
    /// now, or can't be told, and the edit is not to be made. `places` are the pages of `before`
    /// now ([`Document::page_places`]), and `typed` is where the text of a field's edit was typed.
    pub fn follow_edit(&self, before: &PageRecord, places: &PagePlaces, mut edit: Edit, typed: Option<TypedAt>) -> Option<Edit> {
        if let Edit::Batch { label, edits } = edit {
            // One undo step: all of it or nothing.
            let edits = edits.into_iter().map(|e| self.follow_edit(before, places, e, typed)).collect::<Option<Vec<_>>>()?;
            return Some(Edit::Batch { label, edits });
        }
        if let (Edit::SetFieldValue { name, value }, Some(at)) = (&edit, typed) {
            let was = before.named(name).find(|f| at.field.is_none_or(|obj| f.obj == obj))?;
            let (now, _) = self.typed_field_now(before, name, at)?;
            let value = value_now(was, now, value.clone(), true)?;
            return Some(Edit::SetFieldValue { name: name.clone(), value });
        }
        let moved = places.places.iter().enumerate().any(|(i, to)| *to != Some(i));
        // What it is for may be followed, the page it goes to or is put on may not.
        if moved && names_other_pages(&edit) {
            return None;
        }
        if let Some((names, widgets)) = named_fields(&edit) {
            if !names.iter().all(|name| self.same_named(before, name, widgets)) {
                return None;
            }
            if let Edit::SetFieldImageTarget { name, object, image } = edit {
                let was = before.form.iter().find(|f| f.obj == object)?;
                let object = self.field_now(before, was)?.obj;
                return Some(Edit::SetFieldImageTarget { name, object, image });
            }
            if let Edit::SetFieldValue { name, value } = edit {
                let (was, now) = (before.named(&name).next()?, self.named(&name).next()?);
                // A text typed who knows where.
                if was.kind == FieldKind::Text {
                    return None;
                }
                let value = value_now(was, now, value, false)?;
                return Some(Edit::SetFieldValue { name, value });
            }
            if let Edit::ApplyScriptChanges { changes } = &mut edit {
                for change in changes {
                    if let Some(object) = change.object {
                        let was = before.form.iter().find(|f| f.obj == object)?;
                        change.object = Some(self.field_now(before, was)?.obj);
                    }
                }
            }
            return Some(edit);
        }
        // The group a radio button joins.
        if let Edit::AddField { kind: pdfcraft_forms::NewField::Radio { group: Some(group), .. }, .. } = &edit {
            let (then, now) = (before.named(group).next().is_some(), self.named(group).next().is_some());
            if then != now || then && !self.same_named(before, group, false) {
                return None;
            }
        }
        if let Some((page, on)) = on_page(&mut edit) {
            let was = *page;
            let now = places.places.get(was).copied().flatten()?;
            *page = now;
            return match on {
                On::Page => Some(edit),
                On::Annotation(index) => {
                    let index = self.annotation_now(before, (was, index), now)?;
                    *annotation_index(&mut edit)? = index;
                    Some(edit)
                }
                On::Content => self.same_content(before, was, now).then_some(edit),
            };
        }
        // Of the document as a whole; the others go by the order of the pages.
        (!moved && !places.renumbered || matches!(edit, Edit::SetInfo { .. })).then_some(edit)
    }

    /// The place in the `/Annots` of page `page` of what was at `index` of page `was` in `before`.
    fn annotation_now(&self, before: &PageRecord, (was, index): (usize, usize), page: usize) -> Option<usize> {
        let (then, now) = (before.graph.as_ref()?, &self.editor.as_ref()?.cos);
        let before_list = annots(then, before.page_object(was)?);
        let list = annots(now, self.object_of_page(page)?);
        match before_list.get(index)? {
            Object::Ref(obj) => list.iter().position(|o| matches!(o, Object::Ref(now) if self.is_same(before, *obj, *now))),
            // Not an object of its own: the same thing in the same place.
            entry => (list.get(index) == Some(entry) && list.len() == before_list.len()).then_some(index),
        }
    }

    /// Whether the content of page `page` is what that of page `was` was in `before`.
    fn same_content(&self, before: &PageRecord, was: usize, page: usize) -> bool {
        let (Some(then), Some(now)) = (before.graph.as_ref(), self.editor.as_ref().map(|e| &e.cos)) else { return false };
        let (Some(then_page), Some(now_page)) = (before.page_object(was), self.object_of_page(page)) else { return false };
        let (then, now) = (contents(then, then_page), contents(now, now_page));
        then.len() == now.len() && then.iter().zip(&now).all(|(a, b)| Arc::ptr_eq(a, b) || a == b)
    }
}
