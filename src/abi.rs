//! The WebAssembly exports a host calls, and nothing else.
//!
//! Each one wraps the shared implementation in `wasm_helpers::abi`.
//! They are written out rather than generated because a `#[no_mangle]` export
//! has to be compiled into the `cdylib` that ships and cannot be inherited from
//! a dependency -- and because nineteen signatures you can read beat a macro
//! that writes them and reports its errors somewhere else.
//!
//! Three of them are this module's alone. `needs` and `needs_ptr` say what the
//! last compile went looking for and did not find -- packages and font
//! families -- as JSON, so the host can fetch them, `add_file` them, and
//! compile again. A loader that has never heard of them loses nothing but
//! packages. `sources` and `sources_ptr` say which project file each
//! `data-sourcepos` tag in the last HTML compile names, as JSON.
//!
//! `set_asset_url` is accepted and ignored: typst reads a figure out of the
//! file map and embeds it in PDF and HTML output itself, so it needs no URL.
//! It is exported anyway, so that one loader drives every renderer without
//! first asking which it has.

use wasm_helpers::abi;
use wasm_helpers::diagnostic::Compiled;

/// What the last compile could not find, as JSON, for `needs` to hand over.
static mut NEEDS: Option<Vec<u8>> = None;

/// The files the last compile's `data-sourcepos` tags name, as JSON, for
/// `sources` to hand over.
static mut SOURCES: Option<Vec<u8>> = None;

/// What this module is: typst, reading only the files the host handed over.
/// There is no directory in a browser, and a document reaches nothing else --
/// a package is the files the host put under its directory, and a font is a
/// font file the host put anywhere in the map.
fn render(source: &str, title: &str) -> Compiled {
    let today = abi::today().map(|(year, month, day)| crate::typst::Today {
        year,
        month: month as u8,
        day: day as u8,
    });
    let name = abi::main_name();
    let fonts: Vec<(String, Vec<u8>)> = abi::files()
        .into_iter()
        .filter(|(path, _)| crate::typst::is_font(path))
        .collect();
    let outcome =
        crate::typst::render(source, title, &name, &|path| abi::file(path), &fonts, today);
    unsafe {
        NEEDS = Some(outcome.needs.json().into_bytes());
        SOURCES = Some(outcome.sources_json().into_bytes());
    }
    outcome.compiled
}

fn render_html(source: &str, title: &str) -> Compiled {
    let today = abi::today().map(|(year, month, day)| crate::typst::Today {
        year,
        month: month as u8,
        day: day as u8,
    });
    let name = abi::main_name();
    let fonts: Vec<(String, Vec<u8>)> = abi::files()
        .into_iter()
        .filter(|(path, _)| crate::typst::is_font(path))
        .collect();
    let _ = title;
    let outcome = crate::typst::compile_html(source, &name, &|path| abi::file(path), &fonts, today);
    unsafe {
        NEEDS = Some(outcome.needs.json().into_bytes());
        SOURCES = Some(outcome.sources_json().into_bytes());
    }
    outcome.compiled
}

/// Runs one completion request and renders the answer as JSON text.
fn completions(request: &str) -> String {
    use serde_json::{json, Value};
    use typst_ide::CompletionKind;

    let Ok(request) = serde_json::from_str::<Value>(request) else {
        return "null".into();
    };
    let (Some(source), Some(offset)) = (
        request["source"].as_str(),
        request["offset"].as_u64().map(|offset| offset as usize),
    ) else {
        return "null".into();
    };
    let path = request["path"].as_str().unwrap_or("");
    let explicit = request["explicit"].as_bool().unwrap_or(false);
    let listed: Vec<String> = request["files"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .filter_map(|file| file.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let today = abi::today().map(|(year, month, day)| crate::typst::Today {
        year,
        month: month as u8,
        day: day as u8,
    });
    let fonts: Vec<(String, Vec<u8>)> = abi::files()
        .into_iter()
        .filter(|(path, _)| crate::typst::is_font(path))
        .collect();
    let Some((from, options)) = crate::typst::complete(
        source,
        path,
        offset,
        explicit,
        &listed,
        &|path| abi::file(path),
        &fonts,
        today,
    ) else {
        return "null".into();
    };
    let options: Vec<Value> = options
        .into_iter()
        .map(|option| {
            let kind = match option.kind {
                CompletionKind::Syntax => "syntax",
                CompletionKind::Func => "func",
                CompletionKind::Type => "type",
                CompletionKind::Param => "param",
                CompletionKind::Constant => "constant",
                CompletionKind::Path => "path",
                CompletionKind::Package => "package",
                CompletionKind::Label => "label",
                CompletionKind::Font => "font",
                CompletionKind::Symbol(_) => "symbol",
            };
            json!({
                "label": option.label.as_str(),
                "kind": kind,
                "detail": option.detail.as_deref(),
                "apply": option.apply.as_deref(),
            })
        })
        .collect();
    json!({ "from": from, "options": options }).to_string()
}

fn heading(source: &str) -> String {
    crate::typst::title_of(source)
}

/// Completions at a cursor, as JSON, for the editor's autocomplete.
///
/// The request is UTF-8 JSON: `{"path": "main.typ", "source": "<the whole
/// file>", "offset": 123, "explicit": false, "files": ["main.typ", "a.png"]}`.
/// `offset` counts UTF-8 bytes into `source`, and `files` is every project
/// path, for path completion. The other files a document reads are the ones the
/// host already gave `add_file`. The answer is `{"from": <byte offset>,
/// "options": [{"label", "kind", "detail", "apply"}]}`, or `null` when there is
/// nothing to complete; `apply` is typst's snippet text, `${name}` placeholders
/// included. Labels are offered once a compile has produced a document.
///
/// # Safety
/// The pointer and length must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn complete(request: *const u8, request_len: usize) -> usize {
    abi::answer(Ok(completions(abi::text_at(request, request_len))))
}

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    abi::alloc(len)
}

/// # Safety
/// `pointer` and `len` must be exactly what a previous `alloc` returned.
#[no_mangle]
pub unsafe extern "C" fn dealloc(pointer: *mut u8, len: usize) {
    abi::dealloc(pointer, len)
}

/// # Safety
/// The pointers and lengths must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn compile(
    source: *const u8,
    source_len: usize,
    title: *const u8,
    title_len: usize,
) -> usize {
    let source = abi::text_at(source, source_len);
    let title = abi::text_at(title, title_len);
    abi::answer_compiled(render(source, title))
}

/// Compile to Typst's experimental HTML output. The signature intentionally
/// matches `compile`; the host can select the target without changing the
/// file, font, diagnostics, or needs ABI.
///
/// # Safety
/// The pointers and lengths must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn compile_html(
    source: *const u8,
    source_len: usize,
    title: *const u8,
    title_len: usize,
) -> usize {
    let source = abi::text_at(source, source_len);
    let title = abi::text_at(title, title_len);
    abi::answer_compiled(render_html(source, title))
}

/// # Safety
/// `source` and `len` must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn title_of(source: *const u8, len: usize) -> usize {
    abi::answer(Ok(heading(abi::text_at(source, len))))
}

/// # Safety
/// `title` and `len` must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn failure_page(title: *const u8, len: usize) -> usize {
    abi::failure_page(title, len)
}

/// # Safety
/// The pointers and lengths must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn word_diff(
    old: *const u8,
    old_len: usize,
    new: *const u8,
    new_len: usize,
) -> usize {
    abi::word_diff(old, old_len, new, new_len)
}

/// # Safety
/// The pointers and lengths must describe memory written into this module.
#[no_mangle]
pub unsafe extern "C" fn add_file(
    path: *const u8,
    path_len: usize,
    body: *const u8,
    body_len: usize,
) {
    abi::add_file(path, path_len, body, body_len)
}

#[no_mangle]
pub extern "C" fn clear_files() {
    abi::clear_files()
}

/// # Safety
/// The pointers and lengths must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn set_asset_url(
    path: *const u8,
    path_len: usize,
    url: *const u8,
    url_len: usize,
) {
    abi::set_asset_url(path, path_len, url, url_len)
}

/// # Safety
/// The pointer and length must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn set_main(path: *const u8, len: usize) {
    abi::set_main(path, len)
}

/// What `datetime.today()` answers: the module has no clock, so the host hands
/// it one.
#[no_mangle]
pub extern "C" fn set_today(year: i32, month: u32, day: u32) {
    abi::set_today(year, month, day)
}

#[no_mangle]
pub extern "C" fn output_ptr() -> *const u8 {
    abi::output_ptr()
}

#[no_mangle]
pub extern "C" fn ok() -> u32 {
    abi::ok()
}

#[no_mangle]
pub extern "C" fn output_kind() -> u32 {
    abi::output_kind()
}

#[no_mangle]
pub extern "C" fn diagnostics() -> usize {
    abi::diagnostics()
}

#[no_mangle]
pub extern "C" fn diagnostics_ptr() -> *const u8 {
    abi::diagnostics_ptr()
}

/// The length of what the last compile went looking for and did not find, as
/// JSON: `{"packages":[{"namespace","name","version","dir","url"}],"fonts":[]}`.
/// The host fetches each, adds a package's files under `dir` and a font file
/// under any name, and compiles again; an empty list means the document had
/// everything. Zero before any compile.
#[no_mangle]
pub extern "C" fn needs() -> usize {
    unsafe {
        match &*std::ptr::addr_of!(NEEDS) {
            Some(bytes) => bytes.len(),
            None => 0,
        }
    }
}

/// Where that JSON starts.
#[no_mangle]
pub extern "C" fn needs_ptr() -> *const u8 {
    unsafe {
        match &*std::ptr::addr_of!(NEEDS) {
            Some(bytes) => bytes.as_ptr(),
            None => std::ptr::null(),
        }
    }
}

/// The length of the file table of the last compile, as JSON:
/// `["main.typ","other.typ"]`. Entry `T` is the project file that the
/// `data-sourcepos="T:L:C-T:L:C"` attributes of the HTML output name by `T`,
/// with the main file at 0. Only an HTML compile fills it in; a PDF compile
/// leaves it empty. Zero before any compile.
#[no_mangle]
pub extern "C" fn sources() -> usize {
    unsafe {
        match &*std::ptr::addr_of!(SOURCES) {
            Some(bytes) => bytes.len(),
            None => 0,
        }
    }
}

/// Where that JSON starts.
#[no_mangle]
pub extern "C" fn sources_ptr() -> *const u8 {
    unsafe {
        match &*std::ptr::addr_of!(SOURCES) {
            Some(bytes) => bytes.as_ptr(),
            None => std::ptr::null(),
        }
    }
}

/// A page and where each piece of its text came from: `{main, texts, title,
/// capture}` as JSON in, `{html, emissions}` or `{error}` out. See
/// [`crate::provenance`].
///
/// # Safety
/// `input` and `len` must describe UTF-8 written into this module.
#[no_mangle]
pub unsafe extern "C" fn provenance_probe(input: *const u8, len: usize) -> usize {
    abi::answer(Ok(crate::provenance::answer(abi::text_at(input, len))))
}
