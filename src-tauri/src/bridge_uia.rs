// =====================================================================
// UI Automation (v0.7.0) — Windows proqramlarının düymələrini ŞƏKİLLƏ YOX, ADLA tapmaq.
//
// NİYƏ: indiyə qədər bot ekran şəklinə baxıb x/y ilə klikləyirdi — yavaşdır (hər addımda
// şəkil), səhv nöqtəyə düşə bilir (DPI, kiçik düymə) və şəkil çox token yeyir. Windows-un
// öz əlçatanlıq API-si (UI Automation) hər pəncərənin düymələrini, sahələrini, menyularını
// adı və növü ilə verir — ekran oxuyucuları (Narrator) da bunu işlədir.
//
// Axın: ui_tree → nömrələnmiş siyahı ("[12] button «Yadda saxla»") → ui_click / ui_type {ref}.
// Nömrə ilə elementin YOLU (ağacda uşaq indeksləri) yadda qalır; əməldən əvvəl yol yenidən
// gəzilir və ad + növ yoxlanır — pəncərə dəyişibsə köhnə nömrə SƏHV düyməyə basmır,
// `ui_stale` qaytarır (bot ui_tree-ni yenidən çağırır).
//
// Təhlükəsizlik: parol sahəsinə yazmır və dəyərini oxumur; terminal/Run/Explorer kimi
// əmr səthlərində "soruşmadan işlə" rejimində də təsdiq soruşulur (bridge.rs).
// =====================================================================

// Ağacı gəzən hissə yalnız Windows-da işləyir — Linux-da (sınaq) bu köməkçilər istifadəsiz qalır
#![cfg_attr(not(windows), allow(dead_code))]

use super::*;
use std::sync::Mutex;
use std::time::Instant;

/// Gəzilən düyün sayı (böyük pəncərədə — məs. brauzer — ağac on minlərlə olur).
pub(super) const UI_MAX_NODES: usize = 2_500;
/// Siyahıda göstərilən element sayı (botun oxuya biləcəyi həcm).
pub(super) const UI_MAX_REFS: usize = 160;
pub(super) const UI_MAX_DEPTH: usize = 40;
/// Kontekst üçün göstərilən mətn (etiket) sayı.
const UI_MAX_TEXTS: usize = 40;
/// Siyahı bu qədər köhnədirsə yenisi istənir (pəncərə çox güman ki, dəyişib).
const UI_SNAPSHOT_TTL: Duration = Duration::from_secs(10 * 60);
const UI_NAME_MAX: usize = 80;

/// Elementin növü (UIA ControlType id-si → qısa ad, interaktivdirmi).
/// Rəqəmlər Microsoft-un UIA_*ControlTypeId sabitləridir (uiautomation crate-də eyni).
pub(super) fn role_of(ct: i32) -> Option<(&'static str, bool)> {
    Some(match ct {
        50000 => ("button", true),
        50002 => ("checkbox", true),
        50003 => ("combobox", true),
        50004 => ("edit", true),
        50005 => ("link", true),
        50007 => ("listitem", true),
        50011 => ("menuitem", true),
        50013 => ("radio", true),
        50015 => ("slider", true),
        50016 => ("spinner", true),
        50019 => ("tab", true),
        50024 => ("treeitem", true),
        50029 => ("dataitem", true),
        50030 => ("document", true),
        50031 => ("splitbutton", true),
        50035 => ("headeritem", true),
        50020 => ("text", false),
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct UiRef {
    pub path: Vec<u32>,
    pub name: String,
    pub role: &'static str,
    pub ct: i32,
}

struct Snapshot {
    hwnd: isize,
    refs: Vec<UiRef>,
    at: Instant,
}

static SNAP: Mutex<Option<Snapshot>> = Mutex::new(None);

pub(super) fn clean_name(s: &str) -> String {
    let one: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    truncate_chars(one.split_whitespace().collect::<Vec<_>>().join(" ").trim(), UI_NAME_MAX)
}

/// Bir sətir: `[12] button «Yadda saxla»` (+ dəyər, + söndürülüb).
pub(super) fn format_line(n: usize, role: &str, name: &str, value: Option<&str>, password: bool, enabled: bool) -> String {
    let mut s = format!("[{n}] {role}");
    if !name.is_empty() {
        s.push_str(&format!(" «{name}»"));
    }
    if password {
        s.push_str(" (password)");
    } else if let Some(v) = value.filter(|v| !v.is_empty()) {
        s.push_str(&format!(" = «{}»", truncate_chars(v, 60)));
    }
    if !enabled {
        s.push_str(" (disabled)");
    }
    s
}

fn store(hwnd: isize, refs: Vec<UiRef>) {
    if let Ok(mut g) = SNAP.lock() {
        *g = Some(Snapshot { hwnd, refs, at: Instant::now() });
    }
}

/// Nömrəyə görə element (pəncərə + yol). Siyahı yoxdursa / köhnədirsə / nömrə yoxdursa — ui_stale.
pub(super) fn lookup(r: u32) -> Result<(isize, UiRef), OpError> {
    let g = SNAP.lock().map_err(|_| OpError::Other("ui_stale".into()))?;
    let s = g.as_ref().ok_or_else(|| OpError::Other("ui_stale".into()))?;
    if s.at.elapsed() > UI_SNAPSHOT_TTL {
        return Err(OpError::Other("ui_stale".into()));
    }
    let x = s.refs.get((r as usize).wrapping_sub(1)).ok_or_else(|| OpError::Other("ui_stale".into()))?;
    Ok((s.hwnd, x.clone()))
}

/// Təsdiq pəncərəsi üçün: "[12] button «Yadda saxla»".
pub(super) fn describe(r: u32) -> String {
    match lookup(r) {
        Ok((_, x)) => format_line(r as usize, x.role, &x.name, None, false, true),
        Err(_) => format!("[{r}]"),
    }
}

/// "Soruşmadan işlə" rejimində: element terminal/Run/Explorer pəncərəsindədirsə təsdiq lazımdır.
/// Pəncərə məlum deyilsə də soruşulur (ehtiyat).
pub(super) fn needs_approval(r: u32) -> bool {
    match lookup(r) {
        Ok((hwnd, _)) => control::hwnd_needs_approval(hwnd),
        Err(_) => false, // nömrə yoxdursa əməl onsuz da ui_stale ilə dayanacaq
    }
}

// ─── Giriş nöqtələri ───

pub(super) fn op_tree(window: Option<u32>) -> Result<Value, OpError> {
    #[cfg(windows)]
    {
        win::tree(window)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_click(r: u32) -> Result<Value, OpError> {
    let (hwnd, x) = lookup(r)?;
    #[cfg(windows)]
    {
        win::click(hwnd, &x).map(control::after_shot)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, x);
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_type(r: u32, text: &str, submit: bool) -> Result<Value, OpError> {
    let (hwnd, x) = lookup(r)?;
    #[cfg(windows)]
    {
        win::type_into(hwnd, &x, text, submit).map(control::after_shot)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, x, text, submit);
        Err(OpError::Unsupported)
    }
}

// ─── Windows ───
#[cfg(windows)]
mod win {
    use super::*;
    use uiautomation::patterns::{UIExpandCollapsePattern, UIInvokePattern, UISelectionItemPattern, UITogglePattern, UIValuePattern};
    use uiautomation::types::{ExpandCollapseState, Handle};
    use uiautomation::{UIAutomation, UIElement, UITreeWalker};

    fn ui_err(e: uiautomation::Error) -> OpError {
        OpError::Other(format!("ui: {}", truncate_chars(&e.to_string(), 150)))
    }

    /// COM artıq başqa rejimdə açılıbsa (RPC_E_CHANGED_MODE) — COM-u yenidən açmadan.
    fn automation() -> Result<UIAutomation, OpError> {
        UIAutomation::new().or_else(|_| UIAutomation::new_direct()).map_err(ui_err)
    }

    fn foreground() -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        unsafe { GetForegroundWindow() as isize }
    }

    fn children(w: &UITreeWalker, el: &UIElement) -> Vec<UIElement> {
        let mut out = Vec::new();
        let Ok(mut c) = w.get_first_child(el) else { return out };
        loop {
            let next = w.get_next_sibling(&c);
            out.push(c);
            match next {
                Ok(n) if out.len() < 500 => c = n,
                _ => break,
            }
        }
        out
    }

    pub(super) fn tree(window: Option<u32>) -> Result<Value, OpError> {
        let auto = automation()?;
        let hwnd = window.map(|w| w as isize).unwrap_or_else(foreground);
        if hwnd == 0 {
            return Err(OpError::NotFound);
        }
        let root = auto.element_from_handle(Handle::from(hwnd)).map_err(|_| OpError::NotFound)?;
        let title = clean_name(&root.get_name().unwrap_or_default());
        let app = root.get_process_id().ok().and_then(process_name).unwrap_or_default();
        let walker = auto.get_control_view_walker().map_err(ui_err)?;

        let mut refs: Vec<UiRef> = Vec::new();
        let mut lines: Vec<String> = Vec::new();
        let mut texts: Vec<String> = Vec::new();
        let mut visited = 0usize;
        let mut truncated = false;
        // Dərinə-ilk, sıra ilə (ekrandakı oxu sırasına yaxın)
        let mut stack: Vec<(UIElement, Vec<u32>)> = vec![(root, vec![])];
        while let Some((el, path)) = stack.pop() {
            visited += 1;
            if visited > UI_MAX_NODES {
                truncated = true;
                break;
            }
            if !path.is_empty() {
                let ct = el.get_control_type().map(|c| c as i32).unwrap_or(0);
                if let Some((role, interactive)) = role_of(ct) {
                    let off = el.is_offscreen().unwrap_or(false);
                    let rect_ok =
                        el.get_bounding_rectangle().map(|r| r.get_right() > r.get_left() && r.get_bottom() > r.get_top()).unwrap_or(false);
                    if !off && rect_ok {
                        let name = clean_name(&el.get_name().unwrap_or_default());
                        if interactive {
                            if refs.len() < UI_MAX_REFS {
                                let password = el.is_password().unwrap_or(false);
                                let enabled = el.is_enabled().unwrap_or(true);
                                // Dəyər yalnız sahələrdə və heç vaxt parol sahəsində
                                let value = if !password && matches!(role, "edit" | "combobox" | "spinner" | "slider") {
                                    el.get_pattern::<UIValuePattern>().ok().and_then(|p| p.get_value().ok())
                                } else {
                                    None
                                };
                                refs.push(UiRef { path: path.clone(), name: name.clone(), role, ct });
                                lines.push(format_line(refs.len(), role, &name, value.as_deref(), password, enabled));
                            } else {
                                truncated = true;
                            }
                        } else if !name.is_empty() && texts.len() < UI_MAX_TEXTS && !texts.contains(&name) {
                            texts.push(name);
                        }
                    }
                }
            }
            if path.len() < UI_MAX_DEPTH {
                let kids = children(&walker, &el);
                for (i, k) in kids.into_iter().enumerate().rev() {
                    let mut p = path.clone();
                    p.push(i as u32);
                    stack.push((k, p));
                }
            }
        }
        store(hwnd, refs.clone());
        Ok(json!({
            "window": hwnd as u64 as u32,
            "title": title,
            "app": app,
            "elements": lines.join("\n"),
            "texts": texts.join(" · "),
            "count": refs.len(),
            "truncated": truncated,
        }))
    }

    fn process_name(pid: u32) -> Option<String> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) };
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/']).next().map(|s| s.to_string())
    }

    /// Yolu yenidən gəzir və elementin hələ eyni olduğunu yoxlayır (ad + növ).
    fn resolve(auto: &UIAutomation, hwnd: isize, x: &UiRef) -> Result<UIElement, OpError> {
        let stale = || OpError::Other("ui_stale".into());
        let mut el = auto.element_from_handle(Handle::from(hwnd)).map_err(|_| stale())?;
        let walker = auto.get_control_view_walker().map_err(ui_err)?;
        for &i in &x.path {
            let mut c = walker.get_first_child(&el).map_err(|_| stale())?;
            for _ in 0..i {
                c = walker.get_next_sibling(&c).map_err(|_| stale())?;
            }
            el = c;
        }
        let ct = el.get_control_type().map(|c| c as i32).unwrap_or(-1);
        let name = clean_name(&el.get_name().unwrap_or_default());
        // Sahənin adı yazdıqca dəyişə bilər (bəzi proqramlar adı dəyərdən götürür) — sahədə yalnız növ yoxlanır
        if ct != x.ct || (x.role != "edit" && x.role != "document" && name != x.name) {
            return Err(stale());
        }
        Ok(el)
    }

    pub(super) fn click(hwnd: isize, x: &UiRef) -> Result<Value, OpError> {
        let auto = automation()?;
        let el = resolve(&auto, hwnd, x)?;
        if !el.is_enabled().unwrap_or(true) {
            return Err(OpError::Other("ui_disabled".into()));
        }
        // Əvvəl "proqram yolu" (siçansız, pəncərə arxada olsa da işləyir), alınmasa — siçanla klik
        let how = if el.get_pattern::<UIInvokePattern>().and_then(|p| p.invoke()).is_ok() {
            "invoke"
        } else if el.get_pattern::<UITogglePattern>().and_then(|p| p.toggle()).is_ok() {
            "toggle"
        } else if el.get_pattern::<UISelectionItemPattern>().and_then(|p| p.select()).is_ok() {
            "select"
        } else if let Ok(p) = el.get_pattern::<UIExpandCollapsePattern>() {
            let r = match p.get_state() {
                Ok(ExpandCollapseState::Expanded) => p.collapse(),
                _ => p.expand(),
            };
            r.map_err(ui_err)?;
            "expand"
        } else {
            let _ = el.set_focus();
            el.click().map_err(ui_err)?;
            "mouse"
        };
        Ok(json!({ "clicked": x.name, "role": x.role, "how": how }))
    }

    pub(super) fn type_into(hwnd: isize, x: &UiRef, text: &str, submit: bool) -> Result<Value, OpError> {
        let auto = automation()?;
        let el = resolve(&auto, hwnd, x)?;
        if el.is_password().unwrap_or(false) {
            return Err(OpError::Other("password_field".into()));
        }
        if !el.is_enabled().unwrap_or(true) {
            return Err(OpError::Other("ui_disabled".into()));
        }
        // Dəyəri birbaşa qoymaq (sürətli, klaviatura dilindən asılı deyil); alınmasa — fokus + yazı
        let mut how = "value";
        let set = el.get_pattern::<UIValuePattern>().ok().filter(|p| !p.is_readonly().unwrap_or(true)).map(|p| p.set_value(text));
        if !matches!(set, Some(Ok(()))) {
            el.set_focus().map_err(ui_err)?;
            std::thread::sleep(Duration::from_millis(120));
            control::type_now(text)?;
            how = "keyboard";
        }
        if submit {
            let _ = el.set_focus();
            std::thread::sleep(Duration::from_millis(80));
            control::press_now(&[control::KeyName::Enter], 1)?;
        }
        Ok(json!({ "typed": text.chars().count(), "into": x.name, "how": how, "submit": submit }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_and_lines() {
        assert_eq!(role_of(50000), Some(("button", true)));
        assert_eq!(role_of(50004), Some(("edit", true)));
        assert_eq!(role_of(50020), Some(("text", false)));
        assert_eq!(role_of(50033), None, "pane siyahıya düşmür");
        assert_eq!(format_line(3, "button", "Yadda saxla", None, false, true), "[3] button «Yadda saxla»");
        assert_eq!(format_line(4, "edit", "Parol", Some("gizli"), true, true), "[4] edit «Parol» (password)", "parol dəyəri heç vaxt");
        assert_eq!(format_line(5, "edit", "Ad", Some("Elvin"), false, false), "[5] edit «Ad» = «Elvin» (disabled)");
        assert_eq!(clean_name("  Fayl\n\tAç  "), "Fayl Aç");
        assert_eq!(clean_name(&"x".repeat(200)).chars().count(), UI_NAME_MAX, "uzun ad kəsilir");
    }

    #[test]
    fn snapshot_lookup() {
        store(42, vec![UiRef { path: vec![0, 2], name: "OK".into(), role: "button", ct: 50000 }]);
        let (h, r) = lookup(1).unwrap();
        assert_eq!((h, r.name.as_str()), (42, "OK"));
        assert!(matches!(lookup(2), Err(OpError::Other(ref s)) if s == "ui_stale"));
        assert!(matches!(lookup(0), Err(OpError::Other(ref s)) if s == "ui_stale"));
        assert_eq!(describe(1), "[1] button «OK»");
        assert_eq!(describe(9), "[9]");
    }
}
