use super::*;
use std::fmt::Write;
use windows::Win32::UI::Controls::RichEdit as rich;
use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};

const PAGE: usize = 16384;
const EM_SETTEXTEX: u32 = WM_USER + 97;
const EM_SETTARGETDEVICE: u32 = WM_USER + 72;
const EM_SETBKGNDCOLOR: u32 = WM_USER + 67;
const EM_EXLIMITTEXT: u32 = WM_USER + 53;

pub(super) struct Reader {
    edit: HWND,
    title: String,
    text: String,
    start: usize,
    previous: Vec<usize>,
    line: usize,
    options: TextSettings,
    markdown: bool,
    syntax: bool,
    rtl: bool,
}

fn page(text: &str) -> &str {
    if text.len() <= PAGE {
        return text;
    }
    let mut end = PAGE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &text[..end];
    if let Some(i) = prefix.rfind('\n').filter(|i| *i > PAGE / 2) {
        return &prefix[..=i];
    }
    prefix.strip_suffix('\r').unwrap_or(prefix)
}

fn code(name: &str, body: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "dockerfile" | "makefile" | "cmakelists.txt" | "hosts"
    ) || matches!(
        name.rsplit('.').next(),
        Some(
            "rs" | "json"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "css"
                | "html"
                | "xml"
                | "svg"
                | "toml"
                | "yaml"
                | "yml"
                | "c"
                | "cpp"
                | "h"
                | "cs"
                | "go"
                | "py"
                | "java"
                | "kt"
                | "php"
                | "rb"
                | "sh"
                | "ps1"
                | "sql"
                | "ini"
                | "bat"
                | "md"
        )
    ) || ["#!", "<?xml", "{", "["]
        .iter()
        .any(|s| body.trim_start().starts_with(s))
}

// Only our own control words enter the RTF parser. Treat file contents, including
// any apparent RTF header, as literal Unicode. No objects or external links.
fn literal(out: &mut String, s: &str) {
    for u in s.encode_utf16() {
        match u {
            92 | 123 | 125 => {
                out.push('\\');
                out.push(u as u8 as char);
            }
            9 => out.push_str("\\tab "),
            32..=126 => out.push(u as u8 as char),
            _ => write!(out, "\\u{}?", u as i16).unwrap(),
        }
    }
}

fn highlight(out: &mut String, mut s: &str) {
    while let Some(first) = s.chars().next() {
        let (len, color) = if s.starts_with("//") || first == '#' || s.starts_with("--") {
            (s.len(), 4)
        } else if matches!(first, '"' | '\'' | '`') {
            let mut escape = false;
            let mut end = s.len();
            for (i, c) in s.char_indices().skip(1) {
                if !escape && c == first {
                    end = i + 1;
                    break;
                }
                escape = !escape && c == '\\';
            }
            (end, 3)
        } else if first.is_alphanumeric() || first == '_' {
            let n = s
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(s.len());
            let keyword = matches!(
                &s[..n],
                "fn" | "let"
                    | "pub"
                    | "mut"
                    | "struct"
                    | "impl"
                    | "enum"
                    | "use"
                    | "mod"
                    | "match"
                    | "if"
                    | "else"
                    | "for"
                    | "in"
                    | "while"
                    | "return"
                    | "true"
                    | "false"
                    | "null"
                    | "class"
                    | "public"
                    | "private"
                    | "static"
                    | "void"
                    | "int"
                    | "const"
                    | "new"
                    | "function"
                    | "import"
                    | "from"
                    | "as"
                    | "def"
                    | "async"
                    | "await"
                    | "export"
                    | "var"
                    | "SELECT"
                    | "FROM"
                    | "WHERE"
            );
            (
                n,
                if keyword {
                    2
                } else if first.is_ascii_digit() {
                    3
                } else {
                    1
                },
            )
        } else {
            (first.len_utf8(), 1)
        };
        if color != 1 {
            write!(out, "\\cf{color} ").unwrap();
        }
        literal(out, &s[..len]);
        if color != 1 {
            out.push_str("\\cf1 ")
        }
        s = &s[len..];
    }
}

fn format_page(reader: &Reader, palette: Option<Palette>) -> String {
    let mut out = String::from(
        r"{\rtf1\ansi\uc1{\fonttbl{\f0\fmodern Consolas;}{\f1\fswiss Segoe UI;}}{\colortbl;",
    );
    let colors = match palette {
        Some(p) if p == DARK => [
            p.text,
            rgb(132, 187, 255),
            rgb(255, 184, 139),
            rgb(138, 199, 143),
        ],
        Some(p) => [p.text, rgb(34, 66, 186), rgb(161, 44, 31), rgb(32, 110, 63)],
        // SAFETY: the system color query has no pointer arguments.
        None => [unsafe { GetSysColor(COLOR_WINDOWTEXT) }; 4],
    };
    for c in colors {
        write!(
            out,
            "\\red{}\\green{}\\blue{};",
            c & 255,
            (c >> 8) & 255,
            c >> 16
        )
        .unwrap();
    }
    let o = reader.options;
    write!(out, "}}\\f0\\fs{}\\cf1 ", o.font_size.clamp(8, 48) * 3 / 2).unwrap();
    if reader.rtl {
        out.push_str("\\rtlpar\\qr ");
    }
    if reader.markdown {
        out.push_str(r"\f1\fs24\li240\ri240\sa120 ");
        out.push_str(&reader.text);
        out.push_str("}\0");
        return out;
    }
    let current = page(&reader.text[reader.start..]);
    for (i, line) in current.split('\n').enumerate() {
        if i != 0 {
            out.push_str("\\par ")
        }
        if reader.syntax && o.highlight {
            highlight(&mut out, line)
        } else {
            literal(&mut out, line)
        }
    }
    out.push_str("}\0");
    out
}

pub(super) fn refresh(state: &WindowState) {
    let Ok(slot) = state.reader.try_borrow() else {
        return;
    };
    let Some(r) = slot.as_ref() else { return };
    let palette = state.palette.get();
    let rtf = format_page(r, palette);
    // SETTEXTEX contains two DWORDs, ST_DEFAULT and CP_ACP. The generated
    // stream is ASCII with signed Unicode escapes.
    let params = [0u32, 0];
    // SAFETY: synchronous owner-thread messages, buffers live through each call.
    unsafe {
        if !r.markdown && r.text.len() > PAGE {
            let more = if r.start + page(&r.text[r.start..]).len() < r.text.len() {
                " · Ctrl+PgDn"
            } else {
                ""
            };
            let heading = wide(
                &format!("Page {}{more} · {}", r.previous.len() + 1, r.title),
                false,
            );
            SetWindowTextW(state.controls.get().heading, heading.as_ptr());
        }
        SendMessageW(r.edit, WM_SETREDRAW, 0, 0);
        SendMessageW(
            r.edit,
            EM_SETBKGNDCOLOR,
            usize::from(palette.is_none()),
            palette.map_or(0, |p| p.canvas as isize),
        );
        SendMessageW(
            r.edit,
            EM_SETTARGETDEVICE,
            0,
            if r.options.wrap { 0 } else { 1 },
        );
        SendMessageW(
            r.edit,
            EM_SETTEXTEX,
            params.as_ptr() as usize,
            rtf.as_ptr() as isize,
        );
        if r.options.line_numbers {
            let mut fmt = rich::PARAFORMAT2::default();
            fmt.Base.cbSize = size_of::<rich::PARAFORMAT2>() as u32;
            fmt.Base.dwMask = rich::PFM_NUMBERING
                | rich::PFM_NUMBERINGSTART
                | rich::PFM_NUMBERINGTAB
                | rich::PFM_OFFSET;
            fmt.Base.wNumbering = rich::PFN_ARABIC;
            fmt.Base.dxOffset = 960;
            fmt.wNumberingTab = 960;
            fmt.wNumberingStart = u16::try_from(r.line).unwrap_or(1);
            SendMessageW(r.edit, EM_SETSEL, 0, -1);
            SendMessageW(r.edit, rich::EM_SETPARAFORMAT, 0, (&raw const fmt) as isize);
        }
        SendMessageW(r.edit, EM_SETSEL, 0, 0);
        SendMessageW(r.edit, WM_SETREDRAW, 1, 0);
        InvalidateRect(r.edit, null(), 0);
    }
}

pub(super) fn open(
    state: &WindowState,
    title: &str,
    body: String,
    options: TextSettings,
    markdown: bool,
) -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    // SAFETY: only the OS Rich Edit library is loaded. Keep its class registered
    // for the process lifetime. The preview parent owns and destroys the child.
    unsafe {
        if !*READY.get_or_init(|| {
            !LoadLibraryExW(w!("msftedit.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32).is_null()
        }) {
            return false;
        }
        let hwnd = state.hwnd.get();
        let edit = CreateWindowExW(
            0,
            w!("RICHEDIT50W"),
            w!(""),
            WS_CHILD
                | WS_TABSTOP
                | WS_VSCROLL
                | WS_HSCROLL
                | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL) as u32,
            0,
            0,
            1,
            1,
            hwnd,
            29usize as _,
            null_mut(),
            null(),
        );
        if edit.is_null() {
            return false;
        }
        SendMessageW(edit, EM_EXLIMITTEXT, 0, 65536);
        ShowWindow(state.controls.get().content, SW_HIDE);
        state.reader.replace(Some(Reader {
            edit,
            markdown,
            syntax: !markdown && body.len() <= 512 * 1024 && code(title, &body),
            title: title.to_owned(),
            text: body,
            start: 0,
            line: 1,
            previous: Vec::new(),
            options,
            rtl: false,
        }));
        layout(hwnd, state);
        refresh(state);
        ShowWindow(edit, SW_SHOWNOACTIVATE);
        if GetForegroundWindow() == hwnd {
            SetFocus(edit);
        }
    }
    true
}

pub(super) fn close(state: &WindowState) {
    let old = state.reader.take();
    if let Some(r) = old {
        // SAFETY: the reader is detached before destruction can reenter the parent.
        unsafe {
            DestroyWindow(r.edit);
            ShowWindow(state.controls.get().content, SW_SHOWNOACTIVATE);
        }
    }
}

pub(super) fn position(state: &WindowState, rect: RECT) {
    if let Some(r) = state.reader.borrow().as_ref() {
        // SAFETY: layout and reader belong to this window's UI thread.
        unsafe {
            MoveWindow(
                r.edit,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                1,
            );
        }
    }
}

pub(super) fn menu(state: &WindowState, append: &impl Fn(u32, usize, &str)) {
    let slot = state.reader.borrow();
    let Some(r) = slot.as_ref() else { return };
    if r.markdown {
        append(0, 38, "Select all");
        append(0, 39, "Copy selection");
        return;
    }
    let check = |enabled| if enabled { MF_CHECKED } else { 0 };
    if !r.previous.is_empty() {
        append(0, 30, "Previous page")
    }
    if r.start + page(&r.text[r.start..]).len() < r.text.len() {
        append(0, 31, "Next page")
    }
    append(check(r.options.wrap), 32, "Word wrap");
    append(check(r.options.line_numbers), 33, "Line numbers");
    if r.syntax {
        append(check(r.options.highlight), 34, "Syntax highlighting")
    }
    append(0, 35, "Zoom in");
    append(0, 36, "Zoom out");
    append(check(r.rtl), 37, "Right-to-left reading order");
    append(0, 38, "Select all on page");
    append(0, 39, "Copy selection");
}

pub(super) fn shortcut(message: &MSG) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    // SAFETY: the queued message identifies a local child. Verify its parent
    // class and control ID before dispatching a synchronous menu command.
    unsafe {
        if GetDlgCtrlID(message.hwnd) != 29
            || GetKeyState(VK_CONTROL as i32) >= 0
            || GetKeyState(VK_MENU as i32) < 0
        {
            return false;
        }
        let id = match message.wParam as u16 {
            VK_PRIOR => 30,
            VK_NEXT => 31,
            VK_OEM_PLUS | VK_ADD => 35,
            VK_OEM_MINUS | VK_SUBTRACT => 36,
            VK_SHIFT => {
                if GetKeyState(VK_RSHIFT as i32) < 0 {
                    41
                } else {
                    40
                }
            }
            _ => return false,
        };
        let parent = GetParent(message.hwnd);
        let mut name = [0u16; 64];
        let len = GetClassNameW(parent, name.as_mut_ptr(), 64).max(0) as usize;
        if !name[..len].iter().copied().eq(CLASS_NAME.encode_utf16()) {
            return false;
        }
        SendMessageW(parent, WM_COMMAND, id, message.hwnd as isize);
        true
    }
}

pub(super) fn command(state: &WindowState, id: usize) {
    let mut slot = state.reader.borrow_mut();
    let Some(r) = slot.as_mut() else { return };
    if r.markdown && !matches!(id, 38 | 39) {
        return;
    }
    let old = r.options;
    match id {
        30 => {
            if let Some(prev) = r.previous.pop() {
                r.line -= r.text[prev..r.start].matches('\n').count();
                r.start = prev;
            }
        }
        31 => {
            let current = page(&r.text[r.start..]);
            if current.len() + r.start == r.text.len() {
                return;
            }
            r.previous.push(r.start);
            r.line += current.matches('\n').count();
            r.start += current.len();
        }
        32 => r.options.wrap = !r.options.wrap,
        33 => r.options.line_numbers = !r.options.line_numbers,
        34 => r.options.highlight = !r.options.highlight,
        35 => r.options.font_size = r.options.font_size.clamp(8, 46) + 2,
        36 => r.options.font_size = r.options.font_size.clamp(10, 48) - 2,
        37 => r.rtl = !r.rtl,
        40 | 41 => r.rtl = id == 41,
        38 | 39 => {
            let edit = r.edit;
            drop(slot);
            // SAFETY: the live read-only child handles selection and clipboard.
            unsafe {
                SetFocus(edit);
                if id == 38 {
                    SendMessageW(edit, EM_SETSEL, 0, -1);
                } else {
                    SendMessageW(edit, WM_COPY, 0, 0);
                }
            }
            return;
        }
        _ => return,
    }
    let options = r.options;
    drop(slot);
    refresh(state);
    if options != old {
        emit(state, |_| {
            PreviewEvent::TextOptions(state.request.get(), options)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rich_text_pages() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let window = PreviewWindow::create(0, 4, tx, PreviewOptions::default()).unwrap();
        let suffix = "Second page İstanbul 😀 {\\rtf1\\object}";
        window.set_text(
            "Dockerfile",
            format!("{}{suffix}", "A".repeat(PAGE)),
            TextSettings::default(),
        );
        let get = || {
            let edit = window.state.reader.borrow().as_ref().unwrap().edit;
            let mut buf = [0u16; 128];
            // SAFETY: live UI control and bounded output slice.
            let n = unsafe { GetWindowTextW(edit, buf.as_mut_ptr(), buf.len() as i32) };
            String::from_utf16_lossy(&buf[..n as usize])
        };
        assert!(get().contains("AAAA"));
        let edit = window.state.reader.borrow().as_ref().unwrap().edit;
        let mut para = rich::PARAFORMAT2::default();
        para.Base.cbSize = size_of::<rich::PARAFORMAT2>() as u32;
        // SAFETY: EM_GETPARAFORMAT fills a PARAFORMAT2-sized output buffer.
        unsafe {
            SendMessageW(edit, rich::EM_GETPARAFORMAT, 0, (&raw mut para) as isize);
        }
        assert!(
            para.Base.wNumbering == rich::PFN_ARABIC,
            "missing numbering"
        );
        command(&window.state, 31);
        assert_eq!(get(), suffix);
        command(&window.state, 30);
        assert!(get().contains("AAAA"));
        window.set_content("Other", "other");
        assert!(window.state.reader.borrow().is_none());
    }
    #[test]
    fn utf8_boundaries_and_keywords() {
        let input = format!("{}😀é", "x".repeat(PAGE - 1));
        assert_eq!(&input[page(&input).len()..], "😀é");
        let mut out = String::new();
        highlight(&mut out, "let x = \"é\"; // note");
        for token in ["\\cf2 let", "\\cf3 ", "\\cf4 // note"] {
            assert!(out.contains(token))
        }
    }
}

/// Emit only fixed RTF controls. All document text goes through literal().
/// Defer interactive and layout-heavy features to the full renderer.
pub(crate) fn simple_markdown(source: &str) -> Option<String> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
    if source.len() > 16384 || source.starts_with("---\n") {
        return None;
    }
    let mut out = String::new();
    let mut lists: Vec<Option<u64>> = vec![];
    let mut depth = 0usize;
    for event in Parser::new_ext(
        source,
        Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_TASKLISTS,
    ) {
        match event {
            Event::Start(tag) => {
                depth += 1;
                if depth > 24 {
                    return None;
                }
                match tag {
                    Tag::Heading { level, .. } => {
                        let size = match level as u8 {
                            1 => 42,
                            2 => 36,
                            3 => 31,
                            _ => 27,
                        };
                        write!(out, "{{\\sb180\\b\\fs{size} ").ok()?;
                    }
                    Tag::Paragraph => out.push('{'),
                    Tag::Strong => out.push_str(r"{\b "),
                    Tag::Emphasis => out.push_str(r"{\i "),
                    Tag::Strikethrough => out.push_str(r"{\strike "),
                    Tag::BlockQuote(_) => out.push_str(r"{\li540\cf2 "),
                    Tag::CodeBlock(kind) => {
                        if matches!(kind,pulldown_cmark::CodeBlockKind::Fenced(ref lang) if lang.as_ref()=="mermaid")
                        {
                            return None;
                        }
                        out.push_str(r"{\f0\fs21\cf2\li400 ");
                    }
                    Tag::List(start) => {
                        lists.push(start);
                        out.push('{');
                    }
                    Tag::Item => {
                        write!(out, "{{\\li{} ", 240 + 240 * lists.len()).ok()?;
                        match lists.last_mut()? {
                            Some(n) => {
                                write!(out, "{}. ", n).ok()?;
                                *n = n.saturating_add(1)
                            }
                            None => out.push_str(r"\bullet  "),
                        }
                    }
                    _ => return None,
                }
            }
            Event::End(tag) => {
                depth = depth.checked_sub(1)?;
                if matches!(tag, TagEnd::List(_)) {
                    lists.pop();
                }
                if matches!(
                    tag,
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::CodeBlock
                ) {
                    out.push_str(r"\par ")
                }
                out.push('}');
            }
            Event::Text(v) => {
                for (i, line) in v.split('\n').enumerate() {
                    if i > 0 {
                        out.push_str(r"\line ")
                    }
                    literal(&mut out, line);
                }
            }
            Event::Code(v) => {
                out.push_str(r"{\f0\cf2 ");
                literal(&mut out, &v);
                out.push('}')
            }
            Event::HardBreak => out.push_str(r"\line "),
            Event::SoftBreak => out.push(' '),
            Event::Rule => out.push_str(r"\emdash\par "),
            _ => return None,
        }
    }
    Some(out)
}
#[test]
fn fast_markdown_is_literal_and_defers_links() {
    let text = simple_markdown("# Title\n\n**Hello** \x60\\object{X}\x60").unwrap();
    assert!(text.contains(r"\b Hello") && text.contains(r"\\object\{X\}"));
    assert!(simple_markdown("[link](https://example.org)").is_none());
    assert!(simple_markdown("![img](a.png)").is_none());
}
