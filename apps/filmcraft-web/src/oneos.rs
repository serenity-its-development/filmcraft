//! The OneOS link: the Craft window's `craft:*` host protocol (ready, open, save, saved, refused, dirty, failed, command)
//! over [`crate::carrier`]. Used only when the host declared `globalThis.__craftHost`; the fork's own upstream host
//! protocol is untouched beside it. The same text in filmcraft, lightcraft and effectcraft (model: materialcraft's host.rs).
//! `craft:command` is refused by name: these apps have no assistant command list yet (`wired: false` in OneOS).
use std::cell::RefCell;
use std::rc::Rc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::js_sys;

use crate::carrier::Carrier;

const MAX_NAME_CHARS: usize = 255;

/// What the fork tells the link about itself.
pub struct Spec {
    /// The app key OneOS knows the editor by, unless `__craftHost.app` names it.
    pub app: &'static str,
    /// The name an open with no usable one gets.
    pub default_name: &'static str,
    /// The largest `craft:open`, refused before a byte is copied.
    pub max_open_bytes: u32,
    /// The media type a saved file goes under.
    pub mime: fn(&str) -> &'static str,
}

#[derive(Default)]
struct Opened {
    session: String,
    name: String,
    version_id: String,
    read_only: bool,
}

#[derive(Clone)]
pub struct Link {
    carrier: Carrier,
    app: String,
    spec: Rc<Spec>,
    opened: Rc<RefCell<Opened>>,
    /// The unsaved-changes state last reported, by session.
    dirty: Rc<RefCell<Option<(String, bool)>>>,
}

/// `scheme://host[:port]` exactly: https, or http only on localhost (the dev estate).
fn plain_origin(v: &str) -> bool {
    let Some((scheme, rest)) = v.split_once("://") else { return false };
    let local = rest == "localhost" || rest.starts_with("localhost:") || rest.starts_with("127.0.0.1");
    (scheme == "https" || (scheme == "http" && local)) && !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
}

impl Link {
    /// `None` when OneOS is not the host (no `__craftHost`, or neither a port nor a declared parent origin).
    pub fn new(spec: Spec) -> Option<Self> {
        let declared = crate::carrier::declared()?;
        let window = web_sys::window()?;
        let carrier = Carrier::find(&window, plain_origin)?;
        let app = string(&declared, "app").unwrap_or_else(|| spec.app.to_string());
        Some(Self { carrier, app, spec: Rc::new(spec), opened: Rc::default(), dirty: Rc::default() })
    }

    fn post(&self, fields: &[(&str, JsValue)], transfer: Option<&JsValue>) -> Result<(), String> {
        let m = message(fields).ok_or("couldn't build the message")?;
        self.carrier.post(&m, transfer).map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))
    }

    fn session(&self) -> String {
        self.opened.borrow().session.clone()
    }

    pub fn post_ready(&self) {
        let _ = self.post(&[("type", "craft:ready".into()), ("app", self.app.as_str().into()), ("version", env!("CARGO_PKG_VERSION").into())], None);
    }

    /// The app couldn't start (no WebGL, for example): let the host say so.
    pub fn post_failed(&self, error: &str) {
        let _ = self.post(&[("type", "craft:failed".into()), ("error", error.into())], None);
    }

    fn post_result(&self, id: f64, error: &str) {
        let session = self.session();
        let _ = self.post(&[("type", "craft:result".into()), ("session", session.as_str().into()), ("id", id.into()), ("ok", false.into()), ("error", error.into())], None);
    }

    /// After each frame: tell the host when unsaved changes appear or go away (once per change, per session).
    pub fn post_dirty(&self, dirty: bool) {
        let session = self.session();
        if session.is_empty() || self.dirty.borrow().as_ref() == Some(&(session.clone(), dirty)) {
            return;
        }
        if self.post(&[("type", "craft:dirty".into()), ("session", session.as_str().into()), ("dirty", dirty.into())], None).is_ok() {
            *self.dirty.borrow_mut() = Some((session, dirty));
        }
    }

    /// The person saved or exported `name`: the opened file under its own name is a new version of it, anything else a copy.
    #[allow(dead_code)] // Light saves only through post_save_buffer; the same text in each fork.
    pub fn post_save(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        self.post_save_buffer(name, js_sys::Uint8Array::from(bytes).buffer())
    }

    /// [`Link::post_save`] for a buffer already outside the wasm heap (transferred, not copied).
    pub fn post_save_buffer(&self, name: &str, buffer: js_sys::ArrayBuffer) -> Result<(), String> {
        let (session, base, as_copy) = {
            let opened = self.opened.borrow();
            if opened.session.is_empty() {
                return Err("the host has not opened a session yet".to_string());
            }
            if opened.read_only {
                return Err("this file is open to view; saving is off".to_string());
            }
            (opened.session.clone(), opened.version_id.clone(), name != opened.name)
        };
        self.post(
            &[
                ("type", "craft:save".into()),
                ("session", session.as_str().into()),
                ("name", name.into()),
                ("mime", (self.spec.mime)(name).into()),
                ("baseVersionId", base.as_str().into()),
                ("saveAs", as_copy.into()),
                ("bytes", buffer.clone().into()),
            ],
            Some(&buffer),
        )
    }

    /// Hear the host: `craft:open` hands `on_open` the file (a view, not yet copied); `craft:saved` and `craft:refused`
    /// answer a save; `craft:command` is refused. `notice` shows the person a line.
    pub fn listen(&self, on_open: impl Fn(String, js_sys::Uint8Array) + 'static, notice: impl Fn(String) + 'static) {
        let link = self.clone();
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            if !link.carrier.heard(&event) {
                return;
            }
            let data = event.data();
            let Some(kind) = string(&data, "type") else { return };
            match kind.as_str() {
                "craft:open" => {
                    let Some(session) = string(&data, "session").filter(|s| !s.is_empty()) else { return };
                    let name: String = string(&data, "name")
                        .filter(|n| !n.trim().is_empty())
                        .map(|n| n.chars().take(MAX_NAME_CHARS).map(|c| if c == '/' || c == '\\' { '_' } else { c }).collect())
                        .unwrap_or_else(|| link.spec.default_name.to_string());
                    let Some(array) = byte_array(&data) else { return };
                    // The view's own length, as a number: a 4 GiB view must not wrap and pass the check.
                    let len = js_sys::Reflect::get(&array, &"length".into()).ok().and_then(|v| v.as_f64()).unwrap_or(f64::MAX);
                    if len > f64::from(link.spec.max_open_bytes) {
                        notice(format!("Open: {name} is larger than the {} MB this app opens in the browser", link.spec.max_open_bytes >> 20));
                        return;
                    }
                    *link.opened.borrow_mut() =
                        Opened { session, name: name.clone(), version_id: string(&data, "versionId").unwrap_or_default(), read_only: boolean(&data, "readOnly") };
                    on_open(name, array);
                }
                "craft:saved" => {
                    let mut opened = link.opened.borrow_mut();
                    if string(&data, "session").as_deref() == Some(opened.session.as_str())
                        && let Some(version) = string(&data, "versionId")
                    {
                        opened.version_id = version;
                    }
                }
                "craft:refused" => {
                    if string(&data, "session").as_deref() == Some(link.session().as_str()) {
                        notice(format!("Couldn't save: {}", string(&data, "reason").unwrap_or_else(|| "refused".into())));
                    }
                }
                "craft:command" => {
                    let id = js_sys::Reflect::get(&data, &JsValue::from_str("id")).ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
                    link.post_result(id, &format!("method-not-allowed: {} has no assistant command list yet", link.app));
                }
                _ => {}
            }
        });
        if let Some(window) = web_sys::window()
            && self.carrier.listen(&window, on_message.as_ref().unchecked_ref())
        {
            // The listener lives as long as the editor.
            on_message.forget();
        }
    }
}

fn message(fields: &[(&str, JsValue)]) -> Option<js_sys::Object> {
    let m = js_sys::Object::new();
    for (key, value) in fields {
        js_sys::Reflect::set(&m, &JsValue::from_str(key), value).ok()?;
    }
    Some(m)
}

fn string(data: &JsValue, key: &str) -> Option<String> {
    js_sys::Reflect::get(data, &JsValue::from_str(key)).ok()?.as_string()
}

fn boolean(data: &JsValue, key: &str) -> bool {
    js_sys::Reflect::get(data, &JsValue::from_str(key)).ok().and_then(|v| v.as_bool()).unwrap_or(false)
}

/// `bytes` (an `ArrayBuffer` or `Uint8Array`) as a view, not yet copied.
fn byte_array(data: &JsValue) -> Option<js_sys::Uint8Array> {
    let bytes = js_sys::Reflect::get(data, &JsValue::from_str("bytes")).ok()?;
    if let Some(array) = bytes.dyn_ref::<js_sys::Uint8Array>() {
        Some(array.clone())
    } else if bytes.is_instance_of::<js_sys::ArrayBuffer>() {
        Some(js_sys::Uint8Array::new(&bytes))
    } else {
        None
    }
}
