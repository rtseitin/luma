//! Form controls in a document: what the user's clicks and keys change,
//! and what a form submits ([HTML §4.10.21][submit]).
//!
//! [submit]: https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#form-submission-algorithm
//!
//! A control's state lives in its attributes, as in the markup: a text
//! field's `value`, a checkbox's `checked`, an option's `selected`, and a
//! textarea's text. Typing and clicking edit those, and the page is
//! restyled.
//!
//! Submission builds the form data set from the successful controls
//! (named, not disabled; checked checkboxes and radios; the button that
//! was pressed) and sends it URL-encoded: in the query for `GET`, in the
//! body for `POST`. `multipart/form-data` forms are sent URL-encoded too,
//! and file inputs send nothing.

use luma_dom::{Document, NodeId};
use luma_layout::{Control, control_kind, selected_option};
use luma_loader::{Request, Url};

/// The element's control kind, if it is an enabled form control.
pub fn control(doc: &Document, id: NodeId) -> Option<Control> {
    let el = doc.element(id)?;
    if el.has_attr("disabled") {
        return None;
    }
    control_kind(el)
}

/// Whether `id` is a control the user types into.
pub fn is_text_entry(doc: &Document, id: NodeId) -> bool {
    matches!(control(doc, id), Some(Control::Text | Control::TextArea))
        && !doc.element(id).is_some_and(|e| e.has_attr("readonly"))
}

/// The form a control belongs to: the one its `form` attribute names, or
/// its nearest `<form>` ancestor.
pub fn form_of(doc: &Document, id: NodeId) -> Option<NodeId> {
    if let Some(name) = doc.element(id).and_then(|e| e.attr("form")) {
        return doc.descendants(doc.root()).find(|&n| {
            doc.element(n)
                .is_some_and(|e| e.name == "form" && e.id() == Some(name))
        });
    }
    doc.ancestors(id)
        .find(|&a| doc.element(a).is_some_and(|e| e.name == "form"))
}

/// The controls of `form`, in document order.
fn controls_of(doc: &Document, form: NodeId) -> Vec<NodeId> {
    doc.descendants(doc.root())
        .filter(|&n| {
            doc.element(n).is_some_and(|e| {
                matches!(e.name.as_str(), "input" | "select" | "textarea" | "button")
            }) && form_of(doc, n) == Some(form)
        })
        .collect()
}

/// Whether `id` submits its form when activated: a submit or image
/// input, or a `<button>` that isn't `type=button` or `reset`.
pub fn is_submit_button(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.element(id) else {
        return false;
    };
    if el.has_attr("disabled") {
        return false;
    }
    let ty = el.attr("type").unwrap_or("").trim().to_ascii_lowercase();
    match el.name.as_str() {
        "input" => matches!(ty.as_str(), "submit" | "image"),
        "button" => !matches!(ty.as_str(), "button" | "reset"),
        _ => false,
    }
}

/// The button that submits `form` when Enter is pressed in a field: its
/// first submit button.
pub fn default_button(doc: &Document, form: NodeId) -> Option<NodeId> {
    controls_of(doc, form)
        .into_iter()
        .find(|&c| is_submit_button(doc, c))
}

/// The control a `<label>` is for: the element its `for` names, or the
/// first control inside it.
pub fn labeled_control(doc: &Document, label: NodeId) -> Option<NodeId> {
    let is_control = |n: NodeId| {
        doc.element(n).is_some_and(|e| {
            matches!(e.name.as_str(), "input" | "select" | "textarea" | "button")
                && control_kind(e) != Some(Control::Hidden)
        })
    };
    match doc.element(label)?.attr("for") {
        Some(id) => doc
            .descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .filter(|&n| is_control(n)),
        None => doc.descendants(label).find(|&n| is_control(n)),
    }
}

/// Toggle a checkbox, or select a radio button (clearing the others of
/// its group). Returns whether anything changed.
pub fn toggle(doc: &mut Document, id: NodeId) -> bool {
    match control(doc, id) {
        Some(Control::Checkbox) => {
            let Some(el) = doc.element_mut(id) else {
                return false;
            };
            if el.has_attr("checked") {
                el.remove_attr("checked");
            } else {
                el.set_attr("checked", "");
            }
            true
        }
        Some(Control::Radio) => {
            if doc.element(id).is_some_and(|e| e.has_attr("checked")) {
                return false;
            }
            let name = doc
                .element(id)
                .and_then(|e| e.attr("name"))
                .map(str::to_owned);
            let form = form_of(doc, id);
            let group: Vec<NodeId> = doc
                .descendants(doc.root())
                .filter(|&n| {
                    n != id
                        && name.is_some()
                        && control(doc, n) == Some(Control::Radio)
                        && doc.element(n).and_then(|e| e.attr("name")) == name.as_deref()
                        && form_of(doc, n) == form
                })
                .collect();
            for other in group {
                if let Some(el) = doc.element_mut(other) {
                    el.remove_attr("checked");
                }
            }
            if let Some(el) = doc.element_mut(id) {
                el.set_attr("checked", "");
            }
            true
        }
        _ => false,
    }
}

/// Choose the option `by` steps after the selected one in a `<select>`
/// (wrapping around). Returns whether the selection changed.
pub fn step_select(doc: &mut Document, select: NodeId, by: isize) -> bool {
    let options: Vec<NodeId> = doc
        .descendants(select)
        .filter(|&n| {
            doc.element(n)
                .is_some_and(|e| e.name == "option" && !e.has_attr("disabled"))
        })
        .collect();
    if options.len() < 2 {
        return false;
    }
    let current = selected_option(doc, select)
        .and_then(|s| options.iter().position(|&o| o == s))
        .unwrap_or(0);
    let next = (current as isize + by).rem_euclid(options.len() as isize) as usize;
    for (i, &o) in options.iter().enumerate() {
        if let Some(el) = doc.element_mut(o) {
            if i == next {
                el.set_attr("selected", "");
            } else {
                el.remove_attr("selected");
            }
        }
    }
    next != current
}

/// The text a text field or textarea holds.
pub fn text_of(doc: &Document, id: NodeId) -> String {
    match control(doc, id) {
        Some(Control::TextArea) => {
            let t = doc.text_content(id);
            t.strip_prefix('\n').map(str::to_owned).unwrap_or(t)
        }
        _ => doc
            .element(id)
            .and_then(|e| e.attr("value"))
            .unwrap_or("")
            .to_owned(),
    }
}

/// Replace the text of a text field or textarea.
pub fn set_text(doc: &mut Document, id: NodeId, text: &str) {
    if control(doc, id) == Some(Control::TextArea) {
        let children: Vec<NodeId> = doc.children(id).collect();
        for c in children {
            doc.detach(c);
        }
        if !text.is_empty() {
            // The parser drops a leading newline; keep one the user typed.
            let stored = if text.starts_with('\n') {
                format!("\n{text}")
            } else {
                text.to_owned()
            };
            doc.append_text(id, &stored);
        }
    } else if let Some(el) = doc.element_mut(id) {
        el.set_attr("value", text);
    }
}

/// The most characters a field accepts (`maxlength`).
pub fn max_length(doc: &Document, id: NodeId) -> usize {
    doc.element(id)
        .and_then(|e| e.attr("maxlength"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(1_000_000)
}

/// The form data set of `form` when submitted with `submitter` (a
/// button, or `None` for implicit submission without one).
pub fn form_data(doc: &Document, form: NodeId, submitter: Option<NodeId>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for id in controls_of(doc, form) {
        let Some(el) = doc.element(id) else { continue };
        if el.has_attr("disabled") {
            continue;
        }
        let Some(name) = el.attr("name").filter(|n| !n.is_empty()) else {
            continue;
        };
        let ty = el.attr("type").unwrap_or("").trim().to_ascii_lowercase();
        let value = match el.name.as_str() {
            "button" => {
                if Some(id) != submitter {
                    continue;
                }
                el.attr("value").unwrap_or("").to_owned()
            }
            "select" => {
                let Some(option) = selected_option(doc, id) else {
                    continue;
                };
                match doc.element(option).and_then(|o| o.attr("value")) {
                    Some(v) => v.to_owned(),
                    None => doc
                        .text_content(option)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                }
            }
            "textarea" => text_of(doc, id).replace('\n', "\r\n"),
            _ => match ty.as_str() {
                "checkbox" | "radio" => {
                    if !el.has_attr("checked") {
                        continue;
                    }
                    el.attr("value").unwrap_or("on").to_owned()
                }
                "submit" => {
                    if Some(id) != submitter {
                        continue;
                    }
                    el.attr("value").unwrap_or("Submit").to_owned()
                }
                "image" => {
                    if Some(id) == submitter {
                        out.push((format!("{name}.x"), "0".to_owned()));
                        out.push((format!("{name}.y"), "0".to_owned()));
                    }
                    continue;
                }
                "button" | "reset" | "file" => continue,
                _ => el.attr("value").unwrap_or("").to_owned(),
            },
        };
        out.push((name.to_owned(), value));
    }
    out
}

/// `application/x-www-form-urlencoded` serialisation (URL §5.2).
pub fn urlencode(data: &[(String, String)]) -> String {
    fn encode(s: &str, out: &mut String) {
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    out.push(b as char);
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    }
    let mut out = String::new();
    for (i, (name, value)) in data.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        encode(name, &mut out);
        out.push('=');
        encode(value, &mut out);
    }
    out
}

/// The request that submitting `form` (of the page at `page`, whose
/// relative URLs resolve against `base`) with
/// `submitter` makes. `None` for forms that can't be submitted: a
/// `dialog` method, or an action that isn't `http`, `https` or `file`.
pub fn submission(
    doc: &Document,
    page: &Url,
    base: &Url,
    form: NodeId,
    submitter: Option<NodeId>,
) -> Option<Request> {
    let el = doc.element(form)?;
    let button = submitter.and_then(|s| doc.element(s));
    // The button's `formaction` and `formmethod` override the form's.
    let action = button
        .and_then(|b| b.attr("formaction"))
        .or_else(|| el.attr("action"))
        .unwrap_or("")
        .trim();
    let method = button
        .and_then(|b| b.attr("formmethod"))
        .or_else(|| el.attr("method"))
        .unwrap_or("get")
        .trim()
        .to_ascii_lowercase();
    let mut url = if action.is_empty() {
        base.clone()
    } else {
        luma_loader::resolve(base, action)?
    };
    if !matches!(url.scheme(), "http" | "https" | "file") || !luma_loader::may_open(page, &url) {
        return None;
    }
    url.set_fragment(None);
    let encoded = urlencode(&form_data(doc, form, submitter));
    match method.as_str() {
        "post" => Some(Request {
            url,
            body: Some((
                "application/x-www-form-urlencoded".to_owned(),
                encoded.into_bytes(),
            )),
            referrer: Some(page.clone()),
        }),
        "dialog" => None,
        _ => {
            url.set_query(Some(&encoded));
            Some(Request {
                url,
                body: None,
                referrer: Some(page.clone()),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(doc: &Document, id: &str) -> NodeId {
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap()
    }

    #[test]
    fn form_data_and_requests() {
        let mut doc = luma_html::parse(
            "<form id=f action='/login?x=1#frag' method=POST>\
             <input name=user value='a b&c'><input type=password name=pw value='p+w'>\
             <input type=hidden name=token value=t0k>\
             <input type=checkbox name=keep id=keep><input type=checkbox name=on checked>\
             <input type=radio name=r value=1 id=r1 checked><input type=radio name=r value=2 id=r2>\
             <select name=s id=s><option value=a>A<option selected>B b<option>C</select>\
             <textarea name=t>\nline1\nline2</textarea>\
             <input name=off value=x disabled><input value=unnamed>\
             <input type=submit name=go value=Go id=go><button name=other value=o id=other>Other</button>\
             </form><input name=outside value=1 form=f>",
        );
        let base = Url::parse("https://example.com/a/page").unwrap();
        let f = find(&doc, "f");
        let (keep, r2, sel) = (find(&doc, "keep"), find(&doc, "r2"), find(&doc, "s"));
        assert!(toggle(&mut doc, keep));
        assert!(toggle(&mut doc, r2));
        assert!(step_select(&mut doc, sel, 1));
        let req = submission(&doc, &base, &base, f, Some(find(&doc, "go"))).unwrap();
        assert_eq!(req.url.as_str(), "https://example.com/login?x=1");
        let (ty, body) = req.body.unwrap();
        assert_eq!(ty, "application/x-www-form-urlencoded");
        assert_eq!(
            String::from_utf8(body).unwrap(),
            "user=a+b%26c&pw=p%2Bw&token=t0k&keep=on&on=on&r=2&s=C&t=line1%0D%0Aline2&go=Go&outside=1"
        );
        assert_eq!(default_button(&doc, f), Some(find(&doc, "go")));
        // Implicit submission sends no button; GET replaces the query.
        doc.element_mut(f).unwrap().set_attr("method", "get");
        let req = submission(&doc, &base, &base, f, None).unwrap();
        assert!(req.body.is_none());
        assert!(
            req.url
                .as_str()
                .starts_with("https://example.com/login?user=a+b%26c&")
        );
        assert!(!req.url.as_str().contains("go="));
    }

    #[test]
    fn labels_and_text() {
        let mut doc = luma_html::parse(
            "<label id=l1 for=a>A</label><input id=a><label id=l2>B <input type=checkbox id=b></label>\
             <textarea id=t>old</textarea>",
        );
        assert_eq!(
            labeled_control(&doc, find(&doc, "l1")),
            Some(find(&doc, "a"))
        );
        assert_eq!(
            labeled_control(&doc, find(&doc, "l2")),
            Some(find(&doc, "b"))
        );
        let (a, t) = (find(&doc, "a"), find(&doc, "t"));
        set_text(&mut doc, a, "hi");
        assert_eq!(text_of(&doc, a), "hi");
        set_text(&mut doc, t, "new\ntext");
        assert_eq!(text_of(&doc, t), "new\ntext");
        assert!(is_text_entry(&doc, a) && is_text_entry(&doc, t));
    }
}
