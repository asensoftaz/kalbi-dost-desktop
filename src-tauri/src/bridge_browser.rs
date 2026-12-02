//! Dost brauzeri (v0.6.0): bot istifadəçinin kompüterində veb saytlarla işləyir —
//! səhifə açır, oxuyur, düyməyə basır, forma doldurur, şəklini çəkir.
//!
//! `bridge.rs`-in alt moduludur (`mod browser;`). Təsdiq qaydaları `bridge.rs`-dədir.
//!
//! NİYƏ ayrıca profil ("Dost brauzeri"): Chrome (136+) və Edge kənar proqramın
//! istifadəçinin ADİ profilini (hesabları açıq olan) uzaqdan idarə etməsinə icazə
//! vermir — `--remote-debugging-port` standart profil qovluğunda işləmir. Ona görə
//! brauzer `%LOCALAPPDATA%\KalBi Dost\browser-profile` qovluğu ilə açılır; istifadəçi
//! lazım olan saytlara orada bir dəfə özü daxil olur, sonra daxil olmuş qalır.
//! Adi profilə və onun parollarına bu kod heç toxunmur.
//!
//! NİYƏ ekran klikləri yox, DevTools protokolu (CDP): səhifənin mətni və elementləri
//! birbaşa oxunur — piksel təxmini yoxdur, kiçik düymələrdə səhv klik olmur, pəncərə
//! başqa pəncərənin altında qalsa da işləyir. Kliklər yenə "real" siçan hadisəsidir
//! (Input.dispatchMouseEvent) — sayt onu adi klikdən ayıra bilmir.
//!
//! Qorunma: parol sahəsinə bot HEÇ VAXT yazmır (`password_field`), parol dəyəri
//! oxunmur; yalnız http(s) ünvanlar (file:, chrome:, javascript: yox).
//! Bütün funksiyalar bloklayıcıdır — `spawn_blocking` içində çağırılır.

use super::*;
use std::io::{Read as IoRead, Write as IoWrite};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

/// Səhifə mətni bota bu qədər simvol gedir (qalanı kəsilir).
const PAGE_TEXT_MAX: usize = 12_000;
/// Səhifənin yüklənməsini gözləmə həddi.
const LOAD_WAIT: Duration = Duration::from_secs(15);
/// Bir CDP cavabını gözləmə həddi.
const CDP_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const BROWSER_TEXT_MAX: usize = 2_000;
pub(super) const BROWSER_REF_MAX: u32 = 200;

/// Brauzerin profil qovluğu. Sınaqda `KDOST_BROWSER_PROFILE` ilə dəyişdirilir.
fn profile_dir() -> PathBuf {
    if let Ok(p) = std::env::var("KDOST_BROWSER_PROFILE") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("KalBi Dost").join("browser-profile")
}

/// Chrome, yoxdursa Edge (Windows-da Edge həmişə var). `KDOST_BROWSER` — sınaq üçün.
fn browser_exe() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("KDOST_BROWSER") {
        return Some(PathBuf::from(p));
    }
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut c: Vec<PathBuf> = Vec::new();
    for base in [env("ProgramFiles"), env("ProgramFiles(x86)"), env("LOCALAPPDATA")].into_iter().flatten() {
        c.push(base.join(r"Google\Chrome\Application\chrome.exe"));
    }
    for base in [env("ProgramFiles(x86)"), env("ProgramFiles")].into_iter().flatten() {
        c.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
    }
    if cfg!(not(windows)) {
        c.push(PathBuf::from("/usr/bin/google-chrome"));
        c.push(PathBuf::from("/usr/bin/chromium"));
    }
    c.into_iter().find(|p| p.is_file())
}

/// Brauzer işləyirsə onun DevTools portu, yoxsa açırıq.
/// NİYƏ port faylı: Chrome `--remote-debugging-port=0` ilə boş port seçib onu profil qovluğundakı
/// `DevToolsActivePort` faylına yazır — sabit port başqa proqramla toqquşmaz, tətbiq yenidən
/// açılanda da açıq brauzeri tapırıq (istifadəçinin açıq tabları itmir).
fn ensure_browser() -> Result<u16, OpError> {
    // Giriş rejimi açıqdırsa eyni profili ikinci dəfə (portla) açmaq olmaz: Chrome əmri açıq
    // nüsxəyə ötürür, port faylı yaranmır və 15 san boş gözləyirdik. Həm də istifadəçi parol
    // yazarkən bot o pəncərəyə qoşulmamalıdır — giriş rejiminin bütün mənası budur.
    if login_open() {
        return Err(OpError::Other("browser_login_open".into()));
    }
    let dir = profile_dir();
    let port_file = dir.join("DevToolsActivePort");
    if let Some(p) = read_port(&port_file) {
        if http_get(p, "/json/version").is_ok() {
            return Ok(p);
        }
    }
    let _ = fs::remove_file(&port_file);
    fs::create_dir_all(&dir).map_err(|_| OpError::Other("browser_profile".into()))?;
    let exe = browser_exe().ok_or_else(|| OpError::Other("browser_not_found".into()))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--remote-debugging-port=0")
        .arg(format!("--user-data-dir={}", dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        // "Restore pages? Chrome didn't shut down correctly" qabarcığı (canlı, 02.12): brauzer tətbiqdən
        // ayrı yaşayır və kompüter söndürüləndə "səliqəsiz bağlanmış" sayılır — hər açılışda bu qabarcıq
        // CAPTCHA pəncərəsinin üstünü örtürdü. Chromium-un rəsmi açarıdır; tanımayan versiya onu sadəcə nəzərə almır
        .arg("--hide-crash-restore-bubble")
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if std::env::var_os("KDOST_BROWSER_HEADLESS").is_some() {
        cmd.arg("--headless=new");
        #[cfg(unix)]
        cmd.arg("--no-sandbox");
    }
    // Brauzer tətbiqdən asılı deyil: tətbiq bağlansa da istifadəçinin tabları açıq qalır
    cmd.spawn().map_err(|_| OpError::Other("browser_start".into()))?;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(p) = read_port(&port_file) {
            if http_get(p, "/json/version").is_ok() {
                return Ok(p);
            }
        }
    }
    Err(OpError::Other("browser_start".into()))
}

/*
  GİRİŞ REJİMİ (v0.7.1). NİYƏ: Google (Gmail, YouTube, Drive) `--remote-debugging-port` ilə açılmış
  brauzerə girişi rədd edir — "Couldn't sign you in: this browser or app may not be secure" (canlı,
  02.12). İstifadəçi parolu özü yazsa belə. Həll: eyni profili portsuz, adi brauzer kimi açırıq —
  istifadəçi lazım olan saytlara özü girir, bot bu vaxt brauzerə qoşula bilmir (ensure_browser →
  browser_login_open). Pəncərə bağlananda cookie profildə qalır; bot növbəti dəfə portla açanda
  istifadəçi artıq daxil olmuş olur. Parolu bot heç vaxt görmür — "parol ayrıca paneldə" qaydası.
*/
static LOGIN: Mutex<Option<std::process::Child>> = Mutex::new(None);

/// Giriş pəncərəsi hələ açıqdırmı. Bağlanıbsa qeydi təmizləyir.
fn login_open() -> bool {
    let mut g = LOGIN.lock().unwrap_or_else(|e| e.into_inner());
    let running = matches!(g.as_mut().map(|c| c.try_wait()), Some(Ok(None)));
    if !running {
        *g = None;
    }
    running
}

/// İdarə olunan (portlu) brauzeri səliqəli bağlayır. NİYƏ Browser.close, prosesi öldürmək yox:
/// öldürülən Chrome profili "səliqəsiz bağlanmış" sayır və cookie-lərin son yazılışı itə bilər.
fn close_controlled() {
    let port_file = profile_dir().join("DevToolsActivePort");
    let Some(port) = read_port(&port_file) else { return };
    let Ok(ver) = http_get(port, "/json/version") else { return };
    let ws_url = serde_json::from_str::<Value>(&ver).ok().and_then(|v| v["webSocketDebuggerUrl"].as_str().map(str::to_string));
    if let Some(u) = ws_url {
        if let Ok((mut ws, _)) = tungstenite::connect(u.as_str()) {
            let _ = ws.send(Message::text(json!({ "id": 1, "method": "Browser.close" }).to_string()));
            let _ = ws.flush();
        }
    }
    // Brauzer bağlanana və profil kilidini buraxana qədər gözləyirik (ən çox ~8 san)
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(8) && http_get(port, "/json/version").is_ok() {
        std::thread::sleep(Duration::from_millis(250));
    }
    std::thread::sleep(Duration::from_millis(1200));
    let _ = fs::remove_file(&port_file);
}

/// Tray menyusundan: Dost brauzerini giriş rejimində (portsuz) açır.
pub(super) fn open_login(url: &str) -> Result<(), OpError> {
    if login_open() {
        return Ok(());
    }
    let exe = browser_exe().ok_or_else(|| OpError::Other("browser_not_found".into()))?;
    close_controlled();
    let dir = profile_dir();
    fs::create_dir_all(&dir).map_err(|_| OpError::Other("browser_profile".into()))?;
    let child = Command::new(exe)
        .arg(format!("--user-data-dir={}", dir.display()))
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--hide-crash-restore-bubble")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| OpError::Other("browser_start".into()))?;
    *LOGIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    Ok(())
}

fn read_port(f: &Path) -> Option<u16> {
    fs::read_to_string(f).ok()?.lines().next()?.trim().parse().ok()
}

/// Yerli DevTools HTTP sorğusu (yalnız 127.0.0.1). Ayrıca HTTP kitabxanası lazım deyil.
fn http_req(port: u16, method: &str, path: &str) -> Result<String, OpError> {
    let err = |_| OpError::Other("browser_http".into());
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2)).map_err(err)?;
    s.set_read_timeout(Some(Duration::from_secs(5))).map_err(err)?;
    write!(s, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").map_err(err)?;
    // NİYƏ read_to_end yox: Chrome-un DevTools HTTP serveri "Connection: close"-a baxmır,
    // bağlantını açıq saxlayır — read_to_end hər sorğuda 5 s gözləyib xəta verirdi.
    // Ona görə başlıqdakı Content-Length qədər oxuyub dayanırıq.
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            // Bütöv cavab artıq gəlibsə gecikmiş bağlanma xəta sayılmasın
            Err(_) if !buf.is_empty() => break,
            Err(e) => return Err(err(e)),
        };
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 4 * 1024 * 1024 {
            return Err(OpError::Other("browser_http".into()));
        }
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let cl = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok());
            if let Some(cl) = cl {
                if buf.len() >= pos + 4 + cl {
                    buf.truncate(pos + 4 + cl);
                    break;
                }
            }
        }
    }
    let txt = String::from_utf8_lossy(&buf);
    let (head, body) = txt.split_once("\r\n\r\n").ok_or(OpError::Other("browser_http".into()))?;
    if !head.starts_with("HTTP/1.1 200") {
        return Err(OpError::Other("browser_http".into()));
    }
    Ok(body.to_string())
}

fn http_get(port: u16, path: &str) -> Result<String, OpError> {
    http_req(port, "GET", path)
}

/// İşlədiyimiz tab: ilk adi səhifə; yoxdursa yenisi.
fn page_ws(port: u16) -> Result<String, OpError> {
    let list: Value = serde_json::from_str(&http_get(port, "/json/list")?).map_err(|_| OpError::Other("browser_http".into()))?;
    let pick = list.as_array().and_then(|a| {
        a.iter().find(|t| {
            t["type"] == "page"
                && !t["url"].as_str().unwrap_or("").starts_with("devtools://")
                && !t["url"].as_str().unwrap_or("").starts_with("chrome-extension://")
        })
    });
    if let Some(t) = pick {
        if let Some(ws) = t["webSocketDebuggerUrl"].as_str() {
            return Ok(ws.to_string());
        }
    }
    // Chrome 111+ yeni tabı yalnız PUT ilə açır
    let t: Value =
        serde_json::from_str(&http_req(port, "PUT", "/json/new?about:blank")?).map_err(|_| OpError::Other("browser_http".into()))?;
    t["webSocketDebuggerUrl"].as_str().map(str::to_string).ok_or(OpError::Other("browser_http".into()))
}

/// Bir tabla CDP sessiyası.
struct Cdp {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next: u64,
}

impl Cdp {
    fn connect() -> Result<Cdp, OpError> {
        let port = ensure_browser()?;
        let url = page_ws(port)?;
        let (ws, _) = tungstenite::connect(url.as_str()).map_err(|_| OpError::Other("browser_connect".into()))?;
        if let MaybeTlsStream::Plain(s) = ws.get_ref() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
        }
        Ok(Cdp { ws, next: 1 })
    }

    /// Əmr göndərir və cavabını gözləyir (aradakı hadisələr atılır).
    fn call(&mut self, method: &str, params: Value) -> Result<Value, OpError> {
        let id = self.next;
        self.next += 1;
        let msg = json!({ "id": id, "method": method, "params": params }).to_string();
        self.ws.send(Message::text(msg)).map_err(|_| OpError::Other("browser_connect".into()))?;
        let t0 = Instant::now();
        while t0.elapsed() < CDP_TIMEOUT {
            match self.ws.read() {
                Ok(Message::Text(t)) => {
                    let v: Value = serde_json::from_str(t.as_str()).unwrap_or(Value::Null);
                    if v["id"].as_u64() == Some(id) {
                        if let Some(e) = v.get("error") {
                            let m = e["message"].as_str().unwrap_or("error");
                            return Err(OpError::Other(format!("browser: {}", truncate_chars(m, 120))));
                        }
                        return Ok(v["result"].clone());
                    }
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(_) => return Err(OpError::Other("browser_connect".into())),
            }
        }
        Err(OpError::Other("browser_timeout".into()))
    }

    /// JavaScript ifadəsi → dəyər (JSON kimi qaytarılır).
    fn eval(&mut self, expr: &str) -> Result<Value, OpError> {
        let r = self.call("Runtime.evaluate", json!({ "expression": expr, "returnByValue": true, "awaitPromise": true }))?;
        if r.get("exceptionDetails").is_some() {
            return Err(OpError::Other("browser_script".into()));
        }
        Ok(r["result"]["value"].clone())
    }

    /// Səhifə yüklənənə qədər (və ya 15 san) gözləyir.
    fn wait_load(&mut self) {
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_millis(300));
        while t0.elapsed() < LOAD_WAIT {
            if let Ok(v) = self.eval("document.readyState") {
                if v == "complete" {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        // SPA saytlar yüklənəndən sonra da məzmun çəkir — qısa əlavə gözləmə
        std::thread::sleep(Duration::from_millis(600));
    }
}

/// Səhifənin "görünüşü": başlıq, ünvan, nömrələnmiş elementlər və mətn.
/// Elementlərə `data-kdost` nömrəsi yazılır — klik/yazı bu nömrə ilə tapılır.
/// Parol sahəsinin dəyəri heç vaxt oxunmur.
const SNAPSHOT_JS: &str = r#"(() => {
  document.querySelectorAll('[data-kdost]').forEach(e => e.removeAttribute('data-kdost'));
  const vis = e => { const r = e.getBoundingClientRect(); const s = getComputedStyle(e);
    return r.width > 0 && r.height > 0 && s.visibility !== 'hidden' && s.display !== 'none'; };
  const sel = 'a[href],button,input:not([type=hidden]),select,textarea,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[role=option],[contenteditable=true],summary';
  const lines = []; let n = 0;
  for (const e of document.querySelectorAll(sel)) {
    if (!vis(e)) continue;
    if (n >= 200) break;
    n++; e.setAttribute('data-kdost', String(n));
    const tag = e.tagName.toLowerCase();
    const kind = tag === 'a' ? 'link' : tag === 'input' ? 'input:' + (e.type || 'text') : tag === 'select' ? 'select' : tag === 'textarea' ? 'textarea' : (e.getAttribute('role') || 'button');
    const label = (e.getAttribute('aria-label') || e.getAttribute('placeholder') || e.getAttribute('title') || e.getAttribute('name') || '').trim();
    let t;
    if (tag === 'input' && e.type === 'password') t = (label || 'password') + ' (password — the user types it)';
    else if (tag === 'input' || tag === 'textarea') t = label + (e.value ? ' = ' + e.value.slice(0, 60) : '');
    else if (tag === 'select') t = label + ' = ' + (e.options[e.selectedIndex] ? e.options[e.selectedIndex].text : '');
    else t = (e.innerText || label || '').trim();
    lines.push('[' + n + '] ' + kind + ' "' + t.replace(/\s+/g, ' ').slice(0, 90) + '"');
  }
  const text = (document.body ? document.body.innerText : '').replace(/\n{3,}/g, '\n\n');
  return JSON.stringify({ title: document.title, url: location.href, elements: lines.join('\n'), text });
})()"#;

fn snapshot(c: &mut Cdp) -> Result<Value, OpError> {
    let raw = c.eval(SNAPSHOT_JS)?;
    let v: Value = serde_json::from_str(raw.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
    let text = v["text"].as_str().unwrap_or("");
    let cut = text.chars().count() > PAGE_TEXT_MAX;
    Ok(json!({
        "title": truncate_chars(v["title"].as_str().unwrap_or(""), 200),
        "url": truncate_chars(v["url"].as_str().unwrap_or(""), 500),
        "elements": v["elements"].as_str().unwrap_or(""),
        "text": truncate_chars(text, PAGE_TEXT_MAX),
        "truncated": cut,
    }))
}

/// Yalnız veb ünvan. NİYƏ: file: yerli faylı, javascript: kodu, chrome: brauzer ayarlarını açar.
pub(super) fn valid_url(u: &str) -> bool {
    let l = u.trim().to_ascii_lowercase();
    (l.starts_with("https://") || l.starts_with("http://")) && u.len() <= 2000 && !u.chars().any(char::is_whitespace)
}

pub(super) fn op_open(url: &str) -> Result<Value, OpError> {
    if !valid_url(url) {
        return Err(OpError::Unsupported);
    }
    let mut c = Cdp::connect()?;
    c.call("Page.navigate", json!({ "url": url }))?;
    c.wait_load();
    snapshot(&mut c)
}

pub(super) fn op_read() -> Result<Value, OpError> {
    let mut c = Cdp::connect()?;
    snapshot(&mut c)
}

pub(super) fn op_back() -> Result<Value, OpError> {
    let mut c = Cdp::connect()?;
    c.eval("history.back()")?;
    c.wait_load();
    snapshot(&mut c)
}

/// Elementin mərkəzi (görünən yerə sürüşdürülür). Parol sahəsi də qaytarılır ki, yazı rədd olunsun.
fn element_center(c: &mut Cdp, r: u32) -> Result<(f64, f64, bool), OpError> {
    let js = format!(
        r#"(() => {{ const e = document.querySelector('[data-kdost="{r}"]'); if (!e) return null;
        e.scrollIntoView({{block: 'center', inline: 'center'}}); const b = e.getBoundingClientRect();
        return JSON.stringify({{x: b.left + b.width / 2, y: b.top + b.height / 2, pw: e.tagName === 'INPUT' && e.type === 'password'}}); }})()"#
    );
    let v = c.eval(&js)?;
    let s = v.as_str().ok_or(OpError::NotFound)?;
    let p: Value = serde_json::from_str(s).map_err(|_| OpError::NotFound)?;
    Ok((p["x"].as_f64().unwrap_or(0.0), p["y"].as_f64().unwrap_or(0.0), p["pw"].as_bool().unwrap_or(false)))
}

fn mouse_click(c: &mut Cdp, x: f64, y: f64) -> Result<(), OpError> {
    c.call("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }))?;
    c.call("Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }))?;
    c.call("Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }))?;
    Ok(())
}

pub(super) fn op_click(r: u32) -> Result<Value, OpError> {
    let mut c = Cdp::connect()?;
    let (x, y, _) = element_center(&mut c, r)?;
    mouse_click(&mut c, x, y)?;
    c.wait_load();
    snapshot(&mut c)
}

pub(super) fn op_type(r: u32, text: &str, submit: bool) -> Result<Value, OpError> {
    let mut c = Cdp::connect()?;
    let (x, y, pw) = element_center(&mut c, r)?;
    if pw {
        // Parolu bot yazmır — istifadəçi özü daxil edir (həm də model parolu bilməməlidir)
        return Err(OpError::Other("password_field".into()));
    }
    mouse_click(&mut c, x, y)?;
    // Köhnə dəyəri əvəzləyirik (inputda select(), redaktə olunan blokda hamısını seç)
    c.eval(&format!(
        r#"(() => {{ const e = document.querySelector('[data-kdost="{r}"]'); if (!e) return; e.focus();
        if (typeof e.select === 'function') e.select(); else document.execCommand('selectAll'); }})()"#
    ))?;
    c.call("Input.insertText", json!({ "text": text }))?;
    if submit {
        let key = json!({ "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13 });
        let mut down = key.clone();
        down["type"] = json!("keyDown");
        down["text"] = json!("\r");
        let mut up = key;
        up["type"] = json!("keyUp");
        c.call("Input.dispatchKeyEvent", down)?;
        c.call("Input.dispatchKeyEvent", up)?;
        c.wait_load();
    } else {
        std::thread::sleep(Duration::from_millis(300));
    }
    snapshot(&mut c)
}

/// Görünən hissənin şəkli (JPEG, ≤ ~500 KB) — ekran görüntüsü ilə eyni açarlar.
pub(super) fn op_screenshot() -> Result<Value, OpError> {
    let mut c = Cdp::connect()?;
    let m = c.eval("JSON.stringify({w: innerWidth, h: innerHeight})")?;
    let wh: Value = serde_json::from_str(m.as_str().unwrap_or("{}")).unwrap_or(Value::Null);
    let (w, h) = (wh["w"].as_u64().unwrap_or(0) as u32, wh["h"].as_u64().unwrap_or(0) as u32);
    let mut q = 60;
    loop {
        let r = c.call("Page.captureScreenshot", json!({ "format": "jpeg", "quality": q }))?;
        let data = r["data"].as_str().unwrap_or("");
        if data.len() <= 680_000 || q <= 30 {
            return Ok(json!({ "image": format!("data:image/jpeg;base64,{data}"), "width": w, "height": h, "browser": true }));
        }
        q -= 15;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(valid_url("https://example.com/a?b=1"));
        assert!(valid_url("http://localhost:8080"));
        assert!(!valid_url("file:///C:/Windows/win.ini"));
        assert!(!valid_url("javascript:alert(1)"));
        assert!(!valid_url("chrome://settings"));
        assert!(!valid_url("https://a b.com"));
    }

    /// Real brauzer sınağı (Linux, headless Chrome): KDOST_BROWSER_TEST=1 olanda.
    #[test]
    fn real_browser() {
        if std::env::var_os("KDOST_BROWSER_TEST").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("KDOST_BROWSER_PROFILE", dir.path());
        std::env::set_var("KDOST_BROWSER_HEADLESS", "1");
        let page = dir.path().join("p.html");
        fs::write(&page, r#"<html><head><title>Sınaq səhifəsi</title></head><body><h1>Salam</h1>
          <input id=q placeholder="Axtar"><input type=password name=pw placeholder="Parol">
          <button onclick="document.getElementById('out').textContent='basıldı:'+document.getElementById('q').value">Göndər</button>
          <p id=out></p><form onsubmit="event.preventDefault();document.getElementById('out').textContent='submit:'+document.getElementById('s').value"><input id=s name=s></form></body></html>"#).unwrap();
        // file: ünvanı bota qadağandır — sınaqda səhifəni birbaşa CDP ilə açırıq
        let mut c = Cdp::connect().unwrap();
        c.call("Page.navigate", json!({ "url": format!("file://{}", page.display()) })).unwrap();
        c.wait_load();
        drop(c);
        let s = op_read().unwrap();
        assert_eq!(s["title"], "Sınaq səhifəsi");
        let el = s["elements"].as_str().unwrap();
        assert!(el.contains("[1] input:text \"Axtar\""), "{el}");
        assert!(el.contains("(password — the user types it)"), "{el}");
        assert!(el.contains("button \"Göndər\""), "{el}");
        assert_eq!(op_type(2, "gizli", false).unwrap_err(), OpError::Other("password_field".into()));
        op_type(1, "Bakı çayı", false).unwrap();
        let after = op_click(3).unwrap();
        assert!(after["text"].as_str().unwrap().contains("basıldı:Bakı çayı"), "{}", after["text"]);
        let sub = op_type(4, "ənter", true).unwrap();
        assert!(sub["text"].as_str().unwrap().contains("submit:ənter"), "{}", sub["text"]);
        let shot = op_screenshot().unwrap();
        assert!(shot["image"].as_str().unwrap().starts_with("data:image/jpeg;base64,/9j/"));
        assert_eq!(op_open("file:///etc/passwd").unwrap_err(), OpError::Unsupported);
        // İkinci qoşulma eyni brauzeri tapır (yeni proses açmır)
        let port1 = read_port(&dir.path().join("DevToolsActivePort")).unwrap();
        assert_eq!(ensure_browser().unwrap(), port1);
    }
}
