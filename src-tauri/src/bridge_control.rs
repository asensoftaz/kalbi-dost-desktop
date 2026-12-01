//! Terminal və ekran (v0.4.0): PowerShell əmri, ekran görüntüsü, siçan kliki,
//! mətn yazma, klaviatura qısayolu.
//!
//! `bridge.rs`-in alt moduludur (`mod control;`). "Kim icazə verir" yenə
//! `bridge.rs`-dədir (təsdiq matrisi): terminal HƏMİŞƏ soruşulur — "Soruşmadan
//! işlə" rejimində də, çünki bir əmr seçilmiş qovluqlarla məhdudlaşmır və
//! bütün kompüterə toxuna bilər. Ekran/siçan/klaviatura isə həmin rejimdə
//! təsdiqsiz işləyir — yoxsa "bax → bas → bax" dövrəsi hər addımda pəncərə açardı.
//!
//! Ekran kitabxanaları (xcap, enigo) yalnız Windows yığımında var: Linux-da
//! onlar pipewire/X11 tələb edir, tətbiq isə yalnız Windows üçündür. Başqa
//! sistemdə bu əməliyyatlar `unsupported` qaytarır. Sınaq üçün Linux-da da
//! yığmaq olar: `RUSTFLAGS="--cfg kdost_screen"` (Xvfb altında real klik sınağı).
//!
//! Bütün funksiyalar bloklayıcıdır — `spawn_blocking` içində çağırılır.

// Windows olmayan yığımda ekran funksiyaları çağırılmır (yalnız sınaqlarda) —
// "istifadə olunmur" xəbərdarlıqları real problem deyil.
#![cfg_attr(not(any(windows, kdost_screen)), allow(dead_code))]

use super::*;
use std::process::{Child, Command, Stdio};

/// Əmrin uzunluq limiti (simvol). NİYƏ 4000: PowerShell-ə əmr UTF-16 + base64
/// kimi gedir (-EncodedCommand) — 4000 simvol ≈ 21 000 simvolluq sətir, Windows
/// əmr sətrinin 32 767 limitindən xeyli aşağı (qeyri-ASCII hərflər də sığır).
pub(super) const SHELL_CMD_MAX: usize = 4000;
pub(super) const SHELL_TIMEOUT_DEFAULT: u64 = 30;
pub(super) const SHELL_TIMEOUT_MAX: u64 = 120;
/// Hər axından (stdout/stderr) yaddaşa yığılan xam bayt. Artığı oxunub atılır —
/// oxunmasa proses dolu boru (pipe) üstündə ilişib qalardı.
const SHELL_READ_BYTES: usize = 512 * 1024;
/// Bota gedən mətn (hər axın). Ortası kəsilir: əvvəl (nə başladı) və son
/// (xəta adətən sondadır) qalır.
const SHELL_OUT_HEAD: usize = 6_000;
const SHELL_OUT_TAIL: usize = 12_000;
pub(super) const TYPE_MAX_CHARS: usize = 2_000;
/// Bir dəfəyə göndərilən simvol (bax `native::type_text`).
#[cfg(any(windows, kdost_screen))]
const TYPE_CHUNK: usize = 40;
pub(super) const KEY_REPEAT_MAX: u32 = 20;
/// Ekran görüntüsünün uzun tərəfi. 1280 — modelin oxuya biləcəyi detal ilə
/// ölçü (≈150–300 KB) arasında orta; baza nəticəni 1 MB-a qədər qəbul edir.
const SHOT_MAX_SIDE: u32 = 1280;
const SHOT_QUALITY: u8 = 60;
/// JPEG bundan böyükdürsə daha aşağı keyfiyyətlə yenidən sıxılır (base64 ilə
/// 1 MB-lıq nəticə limitinə sığsın).
const SHOT_MAX_BYTES: usize = 500 * 1024;

// =====================================================================
// Terminal
// =====================================================================

/// Əmrin işləyəcəyi qovluq: boşdursa ilk seçilmiş qovluq, heç qovluq seçilməyibsə
/// istifadəçinin ev qovluğu ("~"). NİYƏ ev qovluğu: əmr onsuz da qovluqlarla
/// məhdud deyil (hər dəfə təsdiq soruşulur) — "Notepad-ı aç" üçün qovluq seçməyi
/// tələb etmək mənasız maneə idi (canlı sınaq 28.11). Açıq verilən `cwd` isə yenə
/// seçilmiş qovluqda olmalıdır. Həm təsdiqdən əvvəl (precheck — pəncərədə tam yol
/// görünsün), həm icrada çağırılır. Qaytarır: (mütləq yol, müqavilə yolu "Qovluq/alt").
pub(super) fn shell_cwd(folders: &[Folder], cwd: &str) -> Result<(PathBuf, String), OpError> {
    if cwd.is_empty() {
        if let Some(f) = folders.first() {
            return Ok((f.path.clone(), f.name.clone()));
        }
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .ok_or(OpError::NoFolders)?;
        return Ok((home, "~".to_string()));
    }
    match resolve(folders, cwd)? {
        Resolved::Roots => Err(OpError::Unsupported),
        Resolved::Path { folder, rel, abs } => {
            if !fs::metadata(&abs).map_err(io_err)?.is_dir() {
                return Err(OpError::Unsupported);
            }
            Ok((abs, contract_path(&folder, &rel)))
        }
    }
}

/// Əmri icra edir. `timeout` çağıran tərəfindən işin son vaxtına görə
/// qısaldılır (bax `handle_job`) — vaxtı keçən proses öldürülür.
pub(super) fn op_shell(folders: &[Folder], command: &str, cwd: &str, timeout: Duration) -> Result<Value, OpError> {
    let (dir, shown) = shell_cwd(folders, cwd)?;
    let mut cmd = shell_command(command);
    cmd.current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| OpError::Other(format!("shell: {}", truncate_chars(&e.to_string(), 150))))?;

    let out = Capture::start(child.stdout.take());
    let err = Capture::start(child.stderr.take());

    let started = Instant::now();
    let mut timed_out = false;
    let code = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code(),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                kill_tree(&mut child);
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(40)),
            Err(e) => {
                kill_tree(&mut child);
                return Err(io_err(e));
            }
        }
    };

    // Proses bitib, amma onun işə saldığı başqa proses (məs. "start notepad")
    // borunu açıq saxlaya bilər — oxuyucu axınlar heç vaxt bitməz. Ona görə
    // qısa gözləyib əldə olanı götürürük, axınları gözləmirik.
    let grace = Instant::now() + Duration::from_millis(1500);
    while !(out.done() && err.done()) && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(20));
    }
    let (stdout, t1) = out.text();
    let (stderr, t2) = err.text();
    Ok(json!({
        "exit_code": code,
        "stdout": stdout,
        "stderr": clean_clixml(&stderr),
        "timed_out": timed_out,
        "truncated": t1 || t2,
        "cwd": shown,
    }))
}

// ---------------------------------------------------------------------
// Arxa planda əmr (v0.5.0): quraşdırma, böyük çevirmə — 35 saniyəyə sığmayan iş.
// Çıxış müvəqqəti fayla yazılır (boru yox — oxuyan olmasa boru dolub prosesi
// dayandırardı). Bot `shell_status` ilə arabir baxır, lazım olsa `shell_stop`.
// ---------------------------------------------------------------------

/// Eyni anda ən çox neçə arxa plan əmri (səhvən onlarla proses yığılmasın).
const BG_MAX_RUNNING: usize = 3;
/// Bundan uzun işləyən əmr dayandırılır (uzun tapşırığın özü də 30 dəqiqədir).
const BG_MAX_AGE: Duration = Duration::from_secs(40 * 60);
/// Bitmiş əmrin qeydi bu qədər saxlanılır (bot nəticəni gec soruşa bilər).
const BG_KEEP_DONE: Duration = Duration::from_secs(2 * 60 * 60);

struct BgProc {
    child: Child,
    log: PathBuf,
    started: Instant,
    finished: Option<(Instant, Option<i32>)>,
    killed: bool,
}

fn bg_table() -> &'static Mutex<std::collections::HashMap<String, BgProc>> {
    static T: std::sync::OnceLock<Mutex<std::collections::HashMap<String, BgProc>>> = std::sync::OnceLock::new();
    T.get_or_init(Default::default)
}

/// Kimlik: 16 hex simvol. Bot başqa söz göndərsə (yol, əmr) — tapılmadı.
pub(super) fn valid_bg_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn new_bg_id() -> String {
    // Təsadüfilik üçün kitabxana çəkmirik: vaxt + sayğac + proses id-si hash-lənir.
    // Kimlik gizli açar deyil — yalnız bu kompüterdəki əmrləri bir-birindən ayırır.
    use std::hash::{BuildHasher, Hasher};
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.write_u64(N.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

/// Vəziyyəti yeniləyir: bitənləri qeyd edir, çox uzun işləyəni dayandırır, köhnə qeydləri silir.
fn bg_refresh(t: &mut std::collections::HashMap<String, BgProc>) {
    let now = Instant::now();
    for p in t.values_mut() {
        if p.finished.is_some() {
            continue;
        }
        match p.child.try_wait() {
            Ok(Some(st)) => p.finished = Some((now, st.code())),
            Ok(None) if p.started.elapsed() > BG_MAX_AGE => {
                kill_tree(&mut p.child);
                let _ = p.child.wait();
                p.killed = true;
                p.finished = Some((now, None));
            }
            Ok(None) => {}
            Err(_) => p.finished = Some((now, None)),
        }
    }
    t.retain(|_, p| match p.finished {
        Some((at, _)) if now.duration_since(at) > BG_KEEP_DONE => {
            let _ = fs::remove_file(&p.log);
            false
        }
        _ => true,
    });
}

pub(super) fn op_shell_bg(folders: &[Folder], command: &str, cwd: &str) -> Result<Value, OpError> {
    let (dir, shown) = shell_cwd(folders, cwd)?;
    let mut t = bg_table().lock().unwrap();
    bg_refresh(&mut t);
    if t.values().filter(|p| p.finished.is_none()).count() >= BG_MAX_RUNNING {
        return Err(OpError::Other("busy".into()));
    }
    let logdir = std::env::temp_dir().join("kalbi-dost");
    fs::create_dir_all(&logdir).map_err(io_err)?;
    let id = new_bg_id();
    let log = logdir.join(format!("sh-{id}.log"));
    let out = fs::File::create(&log).map_err(io_err)?;
    let err = out.try_clone().map_err(io_err)?;
    let mut cmd = shell_command(command);
    cmd.current_dir(&dir).stdin(Stdio::null()).stdout(out).stderr(err);
    let child = cmd.spawn().map_err(|e| OpError::Other(format!("shell: {}", truncate_chars(&e.to_string(), 150))))?;
    t.insert(id.clone(), BgProc { child, log, started: Instant::now(), finished: None, killed: false });
    Ok(json!({ "id": id, "background": true, "cwd": shown }))
}

pub(super) fn op_shell_status(id: &str) -> Result<Value, OpError> {
    let mut t = bg_table().lock().unwrap();
    bg_refresh(&mut t);
    let p = t.get(id).ok_or(OpError::NotFound)?;
    // Faylın yalnız sonu oxunur — böyük quraşdırma jurnalı yaddaşı doldurmasın
    let mut f = fs::File::open(&p.log).map_err(io_err)?;
    let len = f.metadata().map_err(io_err)?.len();
    let start = len.saturating_sub(SHELL_READ_BYTES as u64);
    std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(start)).map_err(io_err)?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).map_err(io_err)?;
    let text = clean_clixml(&String::from_utf8_lossy(&buf).replace("\r\n", "\n"));
    let (output, cut) = head_tail(&text, 2_000, 14_000);
    let elapsed = p.finished.map(|(at, _)| at.duration_since(p.started)).unwrap_or_else(|| p.started.elapsed());
    Ok(json!({
        "id": id,
        "running": p.finished.is_none(),
        "exit_code": p.finished.and_then(|(_, c)| c),
        "timed_out": p.killed,
        "elapsed_s": elapsed.as_secs(),
        "output": output,
        "truncated": cut || start > 0,
    }))
}

pub(super) fn op_shell_stop(id: &str) -> Result<Value, OpError> {
    let mut t = bg_table().lock().unwrap();
    let p = t.get_mut(id).ok_or(OpError::NotFound)?;
    let was_running = p.finished.is_none();
    if was_running {
        kill_tree(&mut p.child);
        let _ = p.child.wait();
        p.killed = true;
        p.finished = Some((Instant::now(), None));
    }
    Ok(json!({ "id": id, "stopped": was_running }))
}

/// Boru oxuyucusu: ayrıca axında oxuyur, limitdən sonrasını atır.
struct Capture {
    buf: Arc<Mutex<(Vec<u8>, bool)>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Capture {
    fn start<R: Read + Send + 'static>(src: Option<R>) -> Capture {
        let buf = Arc::new(Mutex::new((Vec::new(), false)));
        let handle = src.map(|mut r| {
            let b = buf.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    match r.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut g = b.lock().unwrap();
                            let room = SHELL_READ_BYTES.saturating_sub(g.0.len());
                            if n > room {
                                g.1 = true;
                            }
                            let take = n.min(room);
                            g.0.extend_from_slice(&chunk[..take]);
                        }
                    }
                }
            })
        });
        Capture { buf, handle }
    }

    fn done(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }

    /// (mətn, kəsildimi). UTF-8 olmayan baytlar "�" olur — PowerShell çıxışı
    /// UTF-8-ə məcbur edilib, köhnə konsol proqramları isə nadir haldır.
    fn text(&self) -> (String, bool) {
        let g = self.buf.lock().unwrap();
        let s = String::from_utf8_lossy(&g.0).replace("\r\n", "\n");
        let (s, cut) = head_tail(&s, SHELL_OUT_HEAD, SHELL_OUT_TAIL);
        (s, g.1 || cut)
    }
}

/// Uzun mətnin əvvəli və sonu, ortada nə qədər buraxıldığı.
fn head_tail(s: &str, head: usize, tail: usize) -> (String, bool) {
    let n = s.chars().count();
    if n <= head + tail {
        return (s.to_string(), false);
    }
    let a: String = s.chars().take(head).collect();
    let b: String = s.chars().skip(n - tail).collect();
    (format!("{a}\n… [{} simvol buraxıldı] …\n{b}", n - head - tail), true)
}

/// PowerShell 5.1 çıxış borusu yönləndiriləndə xətaları bəzən CLIXML kimi
/// yazır ("#< CLIXML <Objs …><S S=\"Error\">…</S>"). Bota oxunaqlı mətn getsin.
fn clean_clixml(s: &str) -> String {
    let Some(rest) = s.trim_start().strip_prefix("#< CLIXML") else {
        return s.to_string();
    };
    let mut out = String::new();
    let mut r = rest;
    const OPEN: &str = "<S S=\"Error\">";
    while let Some(i) = r.find(OPEN) {
        r = &r[i + OPEN.len()..];
        let Some(j) = r.find("</S>") else { break };
        out.push_str(&r[..j]);
        r = &r[j + 4..];
    }
    out.replace("_x000D__x000A_", "\n")
        .replace("_x000A_", "\n")
        .replace("_x000D_", "")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .trim_end()
        .to_string()
}

/// Konsol pəncərəsi açılmasın (tətbiq GUI-dir, qara pəncərə istifadəçini çaşdırır).
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// PowerShell əmrin əvvəlinə: çıxış UTF-8 olsun (yoxsa "ə", "ş" kod səhifəsində
/// itir), irəliləyiş zolağı borunu CLIXML ilə doldurmasın.
#[cfg(windows)]
const PS_PREFIX: &str = "$ProgressPreference='SilentlyContinue';\
[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;\
$OutputEncoding=[System.Text.Encoding]::UTF8;\n";

#[cfg(windows)]
fn system32(exe: &str) -> PathBuf {
    // Tam yol: PATH-dəki eyni adlı saxta fayl işə düşməsin.
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(exe)
}

#[cfg(windows)]
fn shell_command(script: &str) -> Command {
    use std::os::windows::process::CommandExt;
    // -EncodedCommand: dırnaq/xüsusi simvollarla qaçış (escaping) problemi yoxdur —
    // əmr olduğu kimi gedir. -ExecutionPolicy Bypass yalnız bu proses üçündür:
    // npm, yarn kimi alətlər PowerShell-də .ps1 skriptidir və Restricted siyasətdə
    // işləmir. İstifadəçi əmrin özünü təsdiq pəncərəsində görüb icazə verir.
    let full = format!("{PS_PREFIX}{script}");
    let bytes: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let ps = system32(r"WindowsPowerShell\v1.0\powershell.exe");
    let mut c = Command::new(if ps.exists() { ps } else { PathBuf::from("powershell.exe") });
    c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"]);
    c.arg(base64(&bytes));
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Windows olmayan sistemdə (yalnız sınaqlar üçün): adi sh.
#[cfg(not(windows))]
fn shell_command(script: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(script);
    c
}

/// Vaxtı keçəndə əmrin işə saldığı bütün proseslər də dayansın (yalnız
/// PowerShell-i öldürmək kifayət deyil — məs. "ping -t" sağ qalardı).
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new(system32("taskkill.exe"))
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let _ = child.kill();
}

// =====================================================================
// Ekran: ölçü və koordinat çevirməsi (təmiz funksiyalar — sınanır)
// =====================================================================

/// Ekranın (fiziki piksel) kiçildilmiş görüntü ölçüsü. Klik də eyni funksiya
/// ilə hesablanır — bot şəkildə gördüyü nöqtəni deyir, biz geri çeviririk.
/// Ayrıca vəziyyət saxlamağa ehtiyac qalmır (son şəkil hansı ölçüdə idi və s.).
pub(super) fn shot_size(w: u32, h: u32) -> (u32, u32) {
    let w = w.max(1);
    let h = h.max(1);
    let long = w.max(h);
    if long <= SHOT_MAX_SIDE {
        return (w, h);
    }
    let s = SHOT_MAX_SIDE as f64 / long as f64;
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

/// Şəkil koordinatı → ekranın fiziki pikseli. Şəkildən kənar nöqtə `None`
/// (bot təxmin edib — səhv yerə basmaqdansa xəta qaytarmaq yaxşıdır).
pub(super) fn to_physical(x: f64, y: f64, img: (u32, u32), screen: (u32, u32)) -> Option<(i32, i32)> {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= img.0 as f64 || y >= img.1 as f64 {
        return None;
    }
    // Pikselin mərkəzi: kiçildilmiş şəkildə 1 piksel ekranda bir neçə pikseldir.
    let px = ((x.floor() + 0.5) * screen.0 as f64 / img.0 as f64) as i64;
    let py = ((y.floor() + 0.5) * screen.1 as f64 / img.1 as f64) as i64;
    Some((px.min(screen.0 as i64 - 1) as i32, py.min(screen.1 as i64 - 1) as i32))
}

/// RGBA ekran görüntüsü → kiçildilmiş JPEG data URL.
pub(super) fn encode_shot(rgba: image::RgbaImage, target: (u32, u32)) -> Result<String, OpError> {
    let small = image::DynamicImage::ImageRgba8(rgba).resize_exact(target.0, target.1, image::imageops::FilterType::Triangle).to_rgb8();
    let mut q = SHOT_QUALITY;
    loop {
        let mut buf = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, q)
            .encode(small.as_raw(), target.0, target.1, image::ExtendedColorType::Rgb8)
            .map_err(|e| OpError::Other(format!("screen: {}", truncate_chars(&e.to_string(), 150))))?;
        if buf.len() <= SHOT_MAX_BYTES || q <= 30 {
            return Ok(format!("data:image/jpeg;base64,{}", base64(&buf)));
        }
        q -= 15;
    }
}

/// Standart base64 (RFC 4648, "=" ilə). Bir funksiya üçün ayrıca kitabxana
/// çəkməyə dəyməz.
pub(super) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

// =====================================================================
// Klaviatura qısayolu: "ctrl+shift+esc" → düymələr
// =====================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyName {
    Ctrl,
    Alt,
    Shift,
    Win,
    Enter,
    Tab,
    Esc,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Space,
    CapsLock,
    PrintScreen,
    F(u8),
    Char(char),
}

impl KeyName {
    fn is_modifier(self) -> bool {
        matches!(self, KeyName::Ctrl | KeyName::Alt | KeyName::Shift | KeyName::Win)
    }
}

/// Qısayolu təhlil edir. Qayda: ən çox 4 hissə, ən çox bir adi düymə
/// (qalanı ctrl/alt/shift/win), təkrarlanan hissə yoxdur. Sıra: əvvəl
/// dəyişdiricilər, sonda düymə — basılma sırası da belədir.
pub(super) fn parse_keys(s: &str) -> Result<Vec<KeyName>, OpError> {
    let s = s.trim();
    if s.is_empty() || s.chars().count() > 60 {
        return Err(OpError::Unsupported);
    }
    // "ctrl++" → "+" düyməsi
    let parts: Vec<String> = if let Some(base) = s.strip_suffix("++") {
        base.split('+').map(str::to_string).chain(std::iter::once("+".to_string())).collect()
    } else {
        s.split('+').map(str::to_string).collect()
    };
    if parts.len() > 4 {
        return Err(OpError::Unsupported);
    }
    let mut mods = Vec::new();
    let mut main: Option<KeyName> = None;
    for p in parts {
        let k = key_name(p.trim())?;
        if k.is_modifier() {
            if mods.contains(&k) {
                return Err(OpError::Unsupported);
            }
            mods.push(k);
        } else if main.replace(k).is_some() {
            return Err(OpError::Unsupported);
        }
    }
    mods.extend(main);
    Ok(mods)
}

fn key_name(p: &str) -> Result<KeyName, OpError> {
    let l = p.to_lowercase();
    Ok(match l.as_str() {
        "ctrl" | "control" | "ctl" => KeyName::Ctrl,
        "alt" | "option" => KeyName::Alt,
        "shift" => KeyName::Shift,
        "win" | "windows" | "meta" | "super" | "cmd" | "command" => KeyName::Win,
        "enter" | "return" => KeyName::Enter,
        "tab" => KeyName::Tab,
        "esc" | "escape" => KeyName::Esc,
        "backspace" | "bksp" => KeyName::Backspace,
        "delete" | "del" => KeyName::Delete,
        "insert" | "ins" => KeyName::Insert,
        "home" => KeyName::Home,
        "end" => KeyName::End,
        "pageup" | "pgup" => KeyName::PageUp,
        "pagedown" | "pgdn" => KeyName::PageDown,
        "up" | "arrowup" => KeyName::Up,
        "down" | "arrowdown" => KeyName::Down,
        "left" | "arrowleft" => KeyName::Left,
        "right" | "arrowright" => KeyName::Right,
        "space" | "spacebar" => KeyName::Space,
        "capslock" => KeyName::CapsLock,
        "printscreen" | "prtsc" | "printscr" => KeyName::PrintScreen,
        "plus" => KeyName::Char('+'),
        _ => {
            if let Some(n) = l.strip_prefix('f').and_then(|d| d.parse::<u8>().ok()) {
                if (1..=12).contains(&n) {
                    return Ok(KeyName::F(n));
                }
                return Err(OpError::Unsupported);
            }
            let mut it = l.chars();
            match (it.next(), it.next()) {
                // Tək simvol: hərf, rəqəm, durğu işarəsi (idarəetmə simvolu yox).
                (Some(c), None) if !c.is_control() && !c.is_whitespace() => KeyName::Char(c),
                _ => return Err(OpError::Unsupported),
            }
        }
    })
}

// =====================================================================
// Təhlükəsizlik: klaviatura/siçan ilə terminal təsdiqindən yan keçməmək (v0.6.0)
// =====================================================================
//
// NİYƏ: "Soruşmadan işlə" rejimində ekran əməliyyatları təsdiqsizdir. Terminal isə
// HƏMİŞƏ soruşulur. Amma model aldansa (məs. sənəddəki gizli əmr), terminalı
// klaviatura ilə də aça bilərdi: Win+R → "powershell …" → Enter. Təhlükəsizlik
// yoxlaması (29.11) bu yolu göstərdi. İndi:
//   1) Win düyməli hər qısayol, Ctrl+Shift+Esc, Ctrl+Esc, Ctrl+Alt+Del — həmişə soruşulur;
//   2) fokus "əmr səthində"dirsə (Başlat/axtarış, Run pəncərəsi, terminal, Explorer,
//      Tapşırıq meneceri, reyestr) — yazı və düymə həmişə soruşulur;
//   3) klik/sürükləmə həmin səthlərin üzərinə düşürsə — həmişə soruşulur
//      (taskbar-dakı proqram ikonu, masaüstündəki .exe-yə iki klik).

/// Qısayol özü proqram/əmr işə sala bilərmi.
pub(super) fn key_combo_is_dangerous(keys: &[KeyName]) -> bool {
    let has = |k: KeyName| keys.contains(&k);
    has(KeyName::Win)
        || (has(KeyName::Ctrl) && has(KeyName::Shift) && has(KeyName::Esc))
        || (has(KeyName::Ctrl) && has(KeyName::Esc))
        || (has(KeyName::Ctrl) && has(KeyName::Alt) && has(KeyName::Delete))
}

/// Proses (exe adı) əmr işə sala bilən səthdirmi. `class` — pəncərə sinfi (gələcək üçün;
/// hazırda proses adı kifayətdir: Run pəncərəsi də explorer.exe-yə məxsusdur).
pub(super) fn is_command_surface(exe: &str, _class: &str) -> bool {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_ascii_lowercase();
    matches!(
        name.as_str(),
        "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "powershell_ise.exe"
            | "windowsterminal.exe"
            | "wt.exe"
            | "openconsole.exe"
            | "conhost.exe"
            | "wsl.exe"
            | "bash.exe"
            | "mintty.exe"
            | "explorer.exe"
            | "searchhost.exe"
            | "searchapp.exe"
            | "searchui.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "taskmgr.exe"
            | "regedit.exe"
            | "mmc.exe"
    )
}

/// Ekran əməliyyatı "Soruşmadan işlə" rejimində də təsdiq istəməlidirmi.
/// `point` — klik/sürükləmə nöqtəsi (şəkil koordinatı), yazı/düymə üçün `None` (fokus yoxlanır).
pub(super) fn input_needs_approval(keys: Option<&[KeyName]>, point: Option<(f64, f64)>) -> bool {
    if let Some(k) = keys {
        if key_combo_is_dangerous(k) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        let surface = match point {
            Some((x, y)) => native::surface_at(x, y),
            None => native::foreground_surface(),
        };
        // Səthi müəyyən edə bilmədiksə — ehtiyatla soruşuruq
        return surface.unwrap_or(true);
    }
    #[cfg(not(windows))]
    {
        let _ = point;
        false
    }
}

/// Scroll addımı (təkər "çıqqıltısı"): bir çağırışda ±30-dan çox olmasın.
pub(super) const SCROLL_MAX: i32 = 30;

// =====================================================================
// Ekran əməliyyatları (Windows)
// =====================================================================

/// Klikdən/yazıdan sonra ekranın yeni halını da qaytarırıq: bot nəticəni
/// görsün, ayrıca screenshot sorğusu (və təsdiqi) lazım olmasın. Bir az
/// gözləyirik ki, menyu açılsın / pəncərə dəyişsin.
#[cfg(any(windows, kdost_screen))]
const AFTER_ACTION_WAIT: Duration = Duration::from_millis(700);

#[cfg(any(windows, kdost_screen))]
mod native {
    use super::*;
    use enigo::{Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
    use xcap::Monitor;

    fn screen_err(e: impl std::fmt::Display) -> OpError {
        OpError::Other(format!("screen: {}", truncate_chars(&e.to_string(), 150)))
    }

    /// Əsas monitor. NİYƏ yalnız əsas: enigo mütləq koordinatı əsas ekrana
    /// görə hesablayır — ikinci monitorda klik yerini düzgün tapmaya bilər.
    /// Əvvəl düzgün işləyən bir monitor, sonra çoxlu monitor dəstəyi.
    fn primary() -> Result<(Monitor, usize), OpError> {
        let all = Monitor::all().map_err(screen_err)?;
        let count = all.len();
        let idx = all.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0);
        let m = all.into_iter().nth(idx).ok_or_else(|| OpError::Other("screen: monitor yoxdur".into()))?;
        Ok((m, count))
    }

    fn dims(m: &Monitor) -> Result<(i32, i32, u32, u32), OpError> {
        Ok((m.x().map_err(screen_err)?, m.y().map_err(screen_err)?, m.width().map_err(screen_err)?, m.height().map_err(screen_err)?))
    }

    pub(super) fn screenshot() -> Result<Value, OpError> {
        screenshot_monitor(None)
    }

    /// İstənilən monitorun görüntüsü (v0.6.0). NİYƏ klik yenə yalnız əsas monitorda:
    /// enigo mütləq koordinatı əsas ekrana görə hesablayır — ikinci monitorda klik yeri
    /// sınaqdan keçməyib, səhv yerə basmaq riskli olardı. İkinci ekranı GÖRMƏK isə təhlükəsizdir;
    /// lazım olan pəncərəni focus_window ilə əsas ekranda önə gətirmək olar.
    pub(super) fn screenshot_monitor(index: Option<usize>) -> Result<Value, OpError> {
        let all = Monitor::all().map_err(screen_err)?;
        let count = all.len();
        let prim = all.iter().position(|m| m.is_primary().unwrap_or(false)).unwrap_or(0);
        let idx = index.unwrap_or(prim);
        let m = all.get(idx).ok_or_else(|| OpError::Other("bad_monitor".into()))?;
        let (_, _, w, h) = dims(m)?;
        let img = m.capture_image().map_err(screen_err)?;
        let target = shot_size(w, h);
        let url = encode_shot(img, target)?;
        Ok(json!({
            "image": url,
            "width": target.0,
            "height": target.1,
            "screen_width": w,
            "screen_height": h,
            "monitors": count,
            "monitor": idx,
            "primary": idx == prim,
        }))
    }

    /// Şəkil koordinatı → əsas monitorda mütləq fiziki nöqtə.
    fn abs_point(x: f64, y: f64) -> Result<(i32, i32), OpError> {
        let (m, _) = primary()?;
        let (mx, my, w, h) = dims(&m)?;
        let (px, py) = to_physical(x, y, shot_size(w, h), (w, h)).ok_or_else(|| OpError::Other("bad_coordinates".into()))?;
        Ok((mx + px, my + py))
    }

    pub(super) fn scroll(x: f64, y: f64, dy: i32, dx: i32) -> Result<Value, OpError> {
        let (ax, ay) = abs_point(x, y)?;
        let mut e = enigo()?;
        e.move_mouse(ax, ay, Coordinate::Abs).map_err(screen_err)?;
        std::thread::sleep(Duration::from_millis(60));
        if dy != 0 {
            e.scroll(dy.clamp(-SCROLL_MAX, SCROLL_MAX), enigo::Axis::Vertical).map_err(screen_err)?;
        }
        if dx != 0 {
            e.scroll(dx.clamp(-SCROLL_MAX, SCROLL_MAX), enigo::Axis::Horizontal).map_err(screen_err)?;
        }
        Ok(json!({ "scrolled": [dx, dy], "at": [x.floor(), y.floor()] }))
    }

    /// Sürükləmə: başlanğıcda bas → addım-addım apar → sonda burax. NİYƏ addımlarla:
    /// bir sıçrayışla aparanda bir çox proqram (fayl siyahısı, sürgü) sürükləməni tanımır.
    pub(super) fn drag(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Value, OpError> {
        let (ax, ay) = abs_point(x1, y1)?;
        let (bx, by) = abs_point(x2, y2)?;
        let mut e = enigo()?;
        e.move_mouse(ax, ay, Coordinate::Abs).map_err(screen_err)?;
        std::thread::sleep(Duration::from_millis(80));
        e.button(Button::Left, Direction::Press).map_err(screen_err)?;
        let steps = 12;
        let mut r = Ok(());
        for i in 1..=steps {
            let t = i as f64 / steps as f64;
            let cx = ax + ((bx - ax) as f64 * t).round() as i32;
            let cy = ay + ((by - ay) as f64 * t).round() as i32;
            std::thread::sleep(Duration::from_millis(25));
            if let Err(err) = e.move_mouse(cx, cy, Coordinate::Abs) {
                r = Err(err);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(60));
        // Xəta olsa da düymə buraxılsın — yoxsa siçan "basılı" ilişib qalar
        let _ = e.button(Button::Left, Direction::Release);
        r.map_err(screen_err)?;
        Ok(json!({ "dragged": [[x1.floor(), y1.floor()], [x2.floor(), y2.floor()]] }))
    }

    pub(super) fn hover(x: f64, y: f64) -> Result<Value, OpError> {
        let (ax, ay) = abs_point(x, y)?;
        let mut e = enigo()?;
        e.move_mouse(ax, ay, Coordinate::Abs).map_err(screen_err)?;
        Ok(json!({ "hover": [x.floor(), y.floor()] }))
    }

    /// Açıq pəncərələr (başlıq, proqram, vəziyyət). Ən çox 40.
    pub(super) fn windows() -> Result<Value, OpError> {
        let list = xcap::Window::all().map_err(screen_err)?;
        let mut out = Vec::new();
        for w in list {
            let title = w.title().unwrap_or_default();
            if title.trim().is_empty() {
                continue;
            }
            out.push(json!({
                "id": w.id().unwrap_or(0),
                "title": truncate_chars(&title, 120),
                "app": truncate_chars(&w.app_name().unwrap_or_default(), 60),
                "minimized": w.is_minimized().unwrap_or(false),
                "focused": w.is_focused().unwrap_or(false),
            }));
            if out.len() >= 40 {
                break;
            }
        }
        Ok(json!({ "windows": out }))
    }

    fn enigo() -> Result<Enigo, OpError> {
        Enigo::new(&Settings::default()).map_err(screen_err)
    }

    pub(super) fn click(x: f64, y: f64, button: &str, double: bool) -> Result<Value, OpError> {
        let (m, _) = primary()?;
        let (mx, my, w, h) = dims(&m)?;
        let (px, py) = to_physical(x, y, shot_size(w, h), (w, h)).ok_or_else(|| OpError::Other("bad_coordinates".into()))?;
        let b = match button {
            "right" => Button::Right,
            "middle" => Button::Middle,
            _ => Button::Left,
        };
        let mut e = enigo()?;
        e.move_mouse(mx + px, my + py, Coordinate::Abs).map_err(screen_err)?;
        // Pəncərə siçanın gəldiyini "görsün" (hover) — bəzi düymələr yalnız belə reaksiya verir.
        std::thread::sleep(Duration::from_millis(80));
        e.button(b, Direction::Click).map_err(screen_err)?;
        if double {
            std::thread::sleep(Duration::from_millis(70));
            e.button(b, Direction::Click).map_err(screen_err)?;
        }
        drop(e);
        Ok(json!({ "clicked": [x.floor(), y.floor()], "button": button, "double": double }))
    }

    /// Mətni yazır. NİYƏ hissə-hissə: enigo 0.6 Windows-da "\n" üçün həm Enter, həm də
    /// ayrıca "\n" simvolu göndərir — Notepad-da ilk sətirdən sonrası nöqtələrə dönürdü
    /// (canlı sınaq 29.11). Ona görə sətirləri və tabları özümüz ayırırıq (Enter/Tab ayrıca
    /// düymə kimi), uzun sətri isə kiçik hissələrlə göndəririk ki, giriş növbəsi daşmasın.
    pub(super) fn type_text(text: &str) -> Result<Value, OpError> {
        let mut e = enigo()?;
        let norm = text.replace("\r\n", "\n").replace('\r', "\n");
        for (i, line) in norm.split('\n').enumerate() {
            if i > 0 {
                e.key(Key::Return, Direction::Click).map_err(screen_err)?;
                std::thread::sleep(Duration::from_millis(25));
            }
            for (j, part) in line.split('\t').enumerate() {
                if j > 0 {
                    e.key(Key::Tab, Direction::Click).map_err(screen_err)?;
                }
                let chars: Vec<char> = part.chars().collect();
                for chunk in chars.chunks(TYPE_CHUNK) {
                    let s: String = chunk.iter().collect();
                    e.text(&s).map_err(screen_err)?;
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
        }
        Ok(json!({ "typed": text.chars().count() }))
    }

    pub(super) fn press(keys: &[KeyName], repeat: u32) -> Result<Value, OpError> {
        let mut e = enigo()?;
        let (mods, main): (Vec<KeyName>, Vec<KeyName>) = keys.iter().partition(|k| k.is_modifier());
        for _ in 0..repeat {
            for k in &mods {
                e.key(to_key(*k), Direction::Press).map_err(screen_err)?;
            }
            let r = match main.first() {
                Some(k) => e.key(to_key(*k), Direction::Click),
                // Yalnız dəyişdirici ("win") — onun özü basılıb buraxılır.
                None => Ok(()),
            };
            // Xəta olsa da dəyişdiricilər buraxılsın — yoxsa Ctrl "ilişib" qalar.
            for k in mods.iter().rev() {
                let _ = e.key(to_key(*k), Direction::Release);
            }
            r.map_err(screen_err)?;
            if repeat > 1 {
                std::thread::sleep(Duration::from_millis(40));
            }
        }
        Ok(json!({ "pressed": keys.len(), "repeat": repeat }))
    }

    fn to_key(k: KeyName) -> Key {
        match k {
            KeyName::Ctrl => Key::Control,
            KeyName::Alt => Key::Alt,
            KeyName::Shift => Key::Shift,
            KeyName::Win => Key::Meta,
            KeyName::Enter => Key::Return,
            KeyName::Tab => Key::Tab,
            KeyName::Esc => Key::Escape,
            KeyName::Backspace => Key::Backspace,
            KeyName::Delete => Key::Delete,
            KeyName::Insert => Key::Insert,
            KeyName::Home => Key::Home,
            KeyName::End => Key::End,
            KeyName::PageUp => Key::PageUp,
            KeyName::PageDown => Key::PageDown,
            KeyName::Up => Key::UpArrow,
            KeyName::Down => Key::DownArrow,
            KeyName::Left => Key::LeftArrow,
            KeyName::Right => Key::RightArrow,
            KeyName::Space => Key::Space,
            KeyName::CapsLock => Key::CapsLock,
            KeyName::PrintScreen => Key::PrintScr,
            KeyName::F(n) => match n {
                1 => Key::F1,
                2 => Key::F2,
                3 => Key::F3,
                4 => Key::F4,
                5 => Key::F5,
                6 => Key::F6,
                7 => Key::F7,
                8 => Key::F8,
                9 => Key::F9,
                10 => Key::F10,
                11 => Key::F11,
                _ => Key::F12,
            },
            KeyName::Char(c) => char_key(c),
        }
    }

    /// Pəncərəni önə gətirir (lazım olsa kiçildilmişdən bərpa edir).
    /// NİYƏ Alt basırıq: Windows başqa prosesin SetForegroundWindow çağırışını adətən rədd edir
    /// ("fokus oğurluğu" qorunması); son giriş hadisəsi bizdən gələndə icazə verir.
    #[cfg(windows)]
    pub(super) fn focus_window(id: u32) -> Result<Value, OpError> {
        use windows_sys::Win32::UI::WindowsAndMessaging::{BringWindowToTop, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE};
        let exists = xcap::Window::all().map_err(screen_err)?.into_iter().any(|w| w.id().ok() == Some(id));
        if !exists || id == 0 {
            return Err(OpError::NotFound);
        }
        let hwnd = id as usize as windows_sys::Win32::Foundation::HWND;
        unsafe {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
        }
        let mut e = enigo()?;
        let _ = e.key(Key::Alt, Direction::Click);
        drop(e);
        let ok = unsafe { SetForegroundWindow(hwnd) != 0 };
        unsafe {
            BringWindowToTop(hwnd);
        }
        Ok(json!({ "focused": id, "ok": ok }))
    }

    #[cfg(not(windows))]
    pub(super) fn focus_window(_id: u32) -> Result<Value, OpError> {
        Err(OpError::Unsupported)
    }

    /// Pəncərənin prosesinin exe yolu və sinfi.
    #[cfg(windows)]
    pub(super) fn hwnd_surface(hwnd: windows_sys::Win32::Foundation::HWND) -> Option<bool> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            return None;
        }
        let mut cls = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32) };
        let class = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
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
        let exe = String::from_utf16_lossy(&buf[..len as usize]);
        Some(is_command_surface(&exe, &class))
    }

    #[cfg(windows)]
    pub(super) fn foreground_surface() -> Option<bool> {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        hwnd_surface(unsafe { GetForegroundWindow() })
    }

    /// Klik nöqtəsinin altındakı pəncərə (kök pəncərə) əmr səthidirmi.
    #[cfg(windows)]
    pub(super) fn surface_at(x: f64, y: f64) -> Option<bool> {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetAncestor, WindowFromPoint, GA_ROOT};
        let (ax, ay) = abs_point(x, y).ok()?;
        let hwnd = unsafe { WindowFromPoint(POINT { x: ax, y: ay }) };
        if hwnd.is_null() {
            return None;
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        hwnd_surface(if root.is_null() { hwnd } else { root })
    }

    /// Windows-da hərf/rəqəm virtual düymə kodu ilə basılır: Key::Unicode
    /// Ctrl ilə birləşmir (Ctrl+C mətn kimi "c" yazardı). Klaviatura düzülüşündən
    /// (AZ/TR/RU) asılı deyil — VK_C həmişə "C" yerindəki düymədir.
    #[cfg(windows)]
    fn char_key(c: char) -> Key {
        match c.to_ascii_lowercase() {
            'a' => Key::A,
            'b' => Key::B,
            'c' => Key::C,
            'd' => Key::D,
            'e' => Key::E,
            'f' => Key::F,
            'g' => Key::G,
            'h' => Key::H,
            'i' => Key::I,
            'j' => Key::J,
            'k' => Key::K,
            'l' => Key::L,
            'm' => Key::M,
            'n' => Key::N,
            'o' => Key::O,
            'p' => Key::P,
            'q' => Key::Q,
            'r' => Key::R,
            's' => Key::S,
            't' => Key::T,
            'u' => Key::U,
            'v' => Key::V,
            'w' => Key::W,
            'x' => Key::X,
            'y' => Key::Y,
            'z' => Key::Z,
            '0' => Key::Num0,
            '1' => Key::Num1,
            '2' => Key::Num2,
            '3' => Key::Num3,
            '4' => Key::Num4,
            '5' => Key::Num5,
            '6' => Key::Num6,
            '7' => Key::Num7,
            '8' => Key::Num8,
            '9' => Key::Num9,
            other => Key::Unicode(other),
        }
    }

    #[cfg(not(windows))]
    fn char_key(c: char) -> Key {
        Key::Unicode(c)
    }
}

/// Ekran əməliyyatları üçün vahid giriş: Windows-da real iş, başqa yerdə
/// `unsupported` (bot istifadəçiyə "bu kompüterdə mümkün deyil" deyəcək).
pub(super) fn op_screenshot() -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::screenshot()
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        Err(OpError::Unsupported)
    }
}

/// Əməldən sonra ekranın yeni görüntüsünü nəticəyə əlavə edir. Görüntü
/// alınmasa da əməl uğurludur — sadəcə şəkil olmur.
#[cfg(any(windows, kdost_screen))]
fn with_after_shot(mut v: Value) -> Value {
    std::thread::sleep(AFTER_ACTION_WAIT);
    if let Ok(Value::Object(shot)) = native::screenshot() {
        if let Value::Object(m) = &mut v {
            for k in ["image", "width", "height", "screen_width", "screen_height"] {
                if let Some(x) = shot.get(k) {
                    m.insert(k.to_string(), x.clone());
                }
            }
        }
    }
    v
}

// ── UI Automation (bridge_uia.rs) üçün köməkçilər ──

/// Əməldən sonrakı ekran görüntüsü (UIA əməlləri də botun nəticəni görməsi üçün).
pub(super) fn after_shot(v: Value) -> Value {
    #[cfg(any(windows, kdost_screen))]
    {
        with_after_shot(v)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        v
    }
}

/// Fokusdakı sahəyə yazı (şəkilsiz) — UIA dəyəri birbaşa qoya bilməyəndə.
pub(super) fn type_now(text: &str) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::type_text(text)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = text;
        Err(OpError::Unsupported)
    }
}

pub(super) fn press_now(keys: &[KeyName], repeat: u32) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::press(keys, repeat)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = (keys, repeat);
        Err(OpError::Unsupported)
    }
}

/// Pəncərə əmr səthidirsə (terminal, Run, Explorer…) və ya tanınmırsa — təsdiq lazımdır.
pub(super) fn hwnd_needs_approval(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        native::hwnd_surface(hwnd as windows_sys::Win32::Foundation::HWND).unwrap_or(true)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

pub(super) fn op_click(x: f64, y: f64, button: &str, double: bool) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::click(x, y, button, double).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = (x, y, button, double);
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_type(text: &str) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::type_text(text).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = text;
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_key(keys: &[KeyName], repeat: u32) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::press(keys, repeat).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = (keys, repeat);
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_screenshot_monitor(index: Option<usize>) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::screenshot_monitor(index)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = index;
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_scroll(x: f64, y: f64, dy: i32, dx: i32) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::scroll(x, y, dy, dx).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = (x, y, dy, dx);
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_drag(x1: f64, y1: f64, x2: f64, y2: f64) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::drag(x1, y1, x2, y2).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = (x1, y1, x2, y2);
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_hover(x: f64, y: f64) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::hover(x, y).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = (x, y);
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_windows() -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::windows()
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        Err(OpError::Unsupported)
    }
}

pub(super) fn op_focus_window(id: u32) -> Result<Value, OpError> {
    #[cfg(any(windows, kdost_screen))]
    {
        native::focus_window(id).map(with_after_shot)
    }
    #[cfg(not(any(windows, kdost_screen)))]
    {
        let _ = id;
        Err(OpError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }

    #[test]
    fn shot_and_coordinates() {
        assert_eq!(shot_size(1920, 1080), (1280, 720));
        assert_eq!(shot_size(1280, 800), (1280, 800));
        assert_eq!(shot_size(1080, 1920), (720, 1280));
        assert_eq!(shot_size(2560, 1600), (1280, 800));
        assert_eq!(shot_size(3840, 2160), (1280, 720));
        let img = shot_size(1920, 1080);
        // Şəklin mərkəzi → ekranın mərkəzi
        assert_eq!(to_physical(640.0, 360.0, img, (1920, 1080)), Some((960, 540)));
        assert_eq!(to_physical(0.0, 0.0, img, (1920, 1080)), Some((0, 0)));
        assert_eq!(to_physical(1279.9, 719.9, img, (1920, 1080)), Some((1919, 1079)));
        assert_eq!(to_physical(1280.0, 10.0, img, (1920, 1080)), None);
        assert_eq!(to_physical(-1.0, 10.0, img, (1920, 1080)), None);
        assert_eq!(to_physical(f64::NAN, 10.0, img, (1920, 1080)), None);
        // Kiçik ekran: miqyas 1
        assert_eq!(to_physical(100.0, 50.0, (1280, 800), (1280, 800)), Some((100, 50)));
    }

    #[test]
    fn jpeg_encoding() {
        let img = image::RgbaImage::from_fn(1920, 1080, |x, y| image::Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]));
        let url = encode_shot(img, shot_size(1920, 1080)).unwrap();
        assert!(url.starts_with("data:image/jpeg;base64,/9j/"));
        assert!(url.len() < SHOT_MAX_BYTES * 4 / 3 + 100);
    }

    #[test]
    fn key_parsing() {
        use KeyName::*;
        assert_eq!(parse_keys("ctrl+c").unwrap(), vec![Ctrl, Char('c')]);
        assert_eq!(parse_keys("C+Ctrl").unwrap(), vec![Ctrl, Char('c')]);
        assert_eq!(parse_keys("ctrl+shift+esc").unwrap(), vec![Ctrl, Shift, Esc]);
        assert_eq!(parse_keys("Win").unwrap(), vec![Win]);
        assert_eq!(parse_keys("alt+f4").unwrap(), vec![Alt, F(4)]);
        assert_eq!(parse_keys("ctrl++").unwrap(), vec![Ctrl, Char('+')]);
        assert_eq!(parse_keys("Enter").unwrap(), vec![Enter]);
        assert_eq!(parse_keys("win + r").unwrap(), vec![Win, Char('r')]);
        assert!(parse_keys("").is_err());
        assert!(parse_keys("ctrl+ctrl+c").is_err());
        assert!(parse_keys("a+b").is_err());
        assert!(parse_keys("f13").is_err());
        assert!(parse_keys("ctrl+alt+shift+win+x").is_err());
        assert!(parse_keys("hello").is_err());
    }

    #[test]
    fn dangerous_input() {
        let d = |k: &str| key_combo_is_dangerous(&parse_keys(k).unwrap());
        assert!(d("win+r") && d("win") && d("win+x") && d("ctrl+shift+esc") && d("ctrl+esc") && d("ctrl+alt+del"));
        assert!(!d("ctrl+c") && !d("enter") && !d("alt+tab") && !d("ctrl+n") && !d("alt+f4") && !d("ctrl+s"));
        assert!(is_command_surface(r"C:\Windows\System32\cmd.exe", ""));
        assert!(is_command_surface(r"C:\Windows\explorer.exe", "#32770"));
        assert!(is_command_surface(r"C:\Program Files\WindowsApps\Microsoft.WindowsTerminal\WindowsTerminal.exe", ""));
        assert!(is_command_surface("SearchHost.exe", ""));
        assert!(!is_command_surface(r"C:\Windows\notepad.exe", "Notepad"));
        assert!(!is_command_surface(r"C:\Program Files\Google\Chrome\Application\chrome.exe", ""));
        // Linux-da səth yoxlaması yoxdur, yalnız qısayol
        assert!(input_needs_approval(Some(&parse_keys("win+r").unwrap()), None));
        #[cfg(not(windows))]
        assert!(!input_needs_approval(Some(&parse_keys("enter").unwrap()), None));
    }

    #[test]
    fn clixml_and_head_tail() {
        let x = "#< CLIXML\r\n<Objs Version=\"1.1.0.1\"><S S=\"Error\">Get-Item : tapılmadı &lt;x&gt;_x000D__x000A_</S><S S=\"Error\">ikinci_x000D__x000A_</S></Objs>";
        assert_eq!(clean_clixml(x), "Get-Item : tapılmadı <x>\nikinci");
        assert_eq!(clean_clixml("adi xəta"), "adi xəta");
        let (s, cut) = head_tail("abcdefghij", 3, 4);
        assert!(cut);
        assert!(s.starts_with("abc\n") && s.ends_with("\nghij") && s.contains("[3 simvol"));
        assert_eq!(head_tail("abc", 3, 4), ("abc".to_string(), false));
    }

    /// Real ekran sınağı (Linux, Xvfb + xterm): yalnız `--cfg kdost_screen` yığımında
    /// və KDOST_SCREEN_TEST mühit dəyişəni olanda. Windows-da eyni kod SendInput ilə işləyir.
    #[cfg(kdost_screen)]
    #[test]
    fn real_screen_xvfb() {
        let Ok(out_file) = std::env::var("KDOST_SCREEN_TEST") else {
            return;
        };
        let v = op_screenshot().unwrap();
        assert_eq!((v["width"].as_u64(), v["height"].as_u64()), (Some(1280), Some(720)));
        assert_eq!(v["screen_width"], 1920);
        assert!(v["image"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));
        // Mərkəzə klik → siçan ekranın mərkəzində
        let r = op_click(640.0, 360.0, "left", false).unwrap();
        assert!(r["image"].is_string(), "klikdən sonra yeni görüntü");
        let loc = String::from_utf8(Command::new("xdotool").arg("getmouselocation").output().unwrap().stdout).unwrap();
        assert!(loc.starts_with("x:960 y:540"), "{loc}");
        assert_eq!(op_click(1280.0, 0.0, "left", false).unwrap_err(), OpError::Other("bad_coordinates".into()));
        // Yazı + Enter → xterm-dəki `cat` faylına düşür
        // Çoxsətirli mətn: sətirlər Enter ilə ayrılır, artıq simvol düşmür (Notepad xətası 29.11)
        // (ASCII: Xvfb-dəki xterm UTF-8 lokalında deyil; Windows-da Unicode KEYEVENTF_UNICODE ilə gedir)
        op_type("salam 123\nikinci setir uzun-uzun-uzun-uzun-uzun-uzun-uzun-uzun-uzun\r\nuc\tson").unwrap();
        op_key(&parse_keys("enter").unwrap(), 1).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let got = fs::read_to_string(&out_file).unwrap_or_default();
        assert_eq!(got, "salam 123\nikinci setir uzun-uzun-uzun-uzun-uzun-uzun-uzun-uzun-uzun\nuc\tson\n");
    }

    #[cfg(unix)]
    #[test]
    fn shell_background() {
        let dir = tempfile::tempdir().unwrap();
        let folders = vec![Folder { name: "İş".into(), path: dir.path().to_path_buf() }];
        let v = op_shell_bg(&folders, "echo başladı; sleep 1; echo bitdi; exit 4", "").unwrap();
        let id = v["id"].as_str().unwrap().to_string();
        assert!(valid_bg_id(&id) && v["background"] == true);
        let s = op_shell_status(&id).unwrap();
        assert_eq!(s["running"], true);
        std::thread::sleep(Duration::from_millis(1600));
        let s = op_shell_status(&id).unwrap();
        assert_eq!((s["running"].as_bool(), s["exit_code"].as_i64()), (Some(false), Some(4)));
        assert_eq!(s["output"], "başladı\nbitdi\n");
        // Dayandırma: uzun əmr öldürülür
        let v = op_shell_bg(&folders, "sleep 30", "").unwrap();
        let id2 = v["id"].as_str().unwrap().to_string();
        assert_eq!(op_shell_stop(&id2).unwrap()["stopped"], true);
        let s = op_shell_status(&id2).unwrap();
        assert_eq!((s["running"].as_bool(), s["timed_out"].as_bool()), (Some(false), Some(true)));
        assert_eq!(op_shell_stop(&id2).unwrap()["stopped"], false);
        // Eyni anda ən çox 3
        let ids: Vec<String> = (0..3).map(|_| op_shell_bg(&folders, "sleep 30", "").unwrap()["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(op_shell_bg(&folders, "true", "").unwrap_err(), OpError::Other("busy".into()));
        for i in &ids {
            op_shell_stop(i).unwrap();
        }
        assert_eq!(op_shell_status("0123456789abcdef").unwrap_err(), OpError::NotFound);
        assert!(!valid_bg_id("../../etc") && !valid_bg_id("0123456789ABCDEz"));
    }

    #[cfg(unix)]
    #[test]
    fn shell_runs_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("alt")).unwrap();
        let folders = vec![Folder { name: "İş".into(), path: dir.path().to_path_buf() }];
        // Uğurlu əmr, cwd ilk qovluqdur, stderr ayrıca.
        let v = op_shell(&folders, "pwd; echo ş >&2; exit 3", "", Duration::from_secs(10)).unwrap();
        assert_eq!(v["exit_code"], 3);
        assert_eq!(v["stderr"], "ş\n");
        assert_eq!(v["cwd"], "İş");
        assert!(v["stdout"].as_str().unwrap().trim_end().ends_with(&*dir.path().file_name().unwrap().to_string_lossy()));
        // Alt qovluq
        let v = op_shell(&folders, "basename \"$PWD\"", "İş/alt", Duration::from_secs(10)).unwrap();
        assert_eq!(v["stdout"], "alt\n");
        assert_eq!(v["cwd"], "İş/alt");
        // Vaxt bitməsi: proses öldürülür, vaxtında qayıdır.
        let t = Instant::now();
        let v = op_shell(&folders, "echo başladı; sleep 20", "", Duration::from_millis(700)).unwrap();
        assert!(t.elapsed() < Duration::from_secs(4));
        assert_eq!(v["timed_out"], true);
        assert_eq!(v["exit_code"], Value::Null);
        assert_eq!(v["stdout"], "başladı\n");
        // Böyük çıxış kəsilir, proses ilişmir.
        let v = op_shell(&folders, "head -c 2000000 /dev/zero | tr '\\0' 'a'", "", Duration::from_secs(10)).unwrap();
        assert_eq!(v["truncated"], true);
        assert_eq!(v["exit_code"], 0);
        // Qovluqdan kənar cwd və qovluqsuz iş
        assert_eq!(op_shell(&folders, "true", "Başqa", Duration::from_secs(5)).unwrap_err(), OpError::OutsideFolders);
        // Qovluq seçilməyibsə ev qovluğunda işləyir; açıq cwd isə yenə qovluq tələb edir.
        let v = op_shell(&[], "true", "", Duration::from_secs(5)).unwrap();
        assert_eq!((v["cwd"].as_str(), v["exit_code"].as_i64()), (Some("~"), Some(0)));
        assert_eq!(op_shell(&[], "true", "İş", Duration::from_secs(5)).unwrap_err(), OpError::NoFolders);
        // Fon prosesi borunu açıq saxlayır — yenə də tez qayıdırıq.
        let t = Instant::now();
        let v = op_shell(&folders, "sleep 30 & echo ok", "", Duration::from_secs(10)).unwrap();
        assert!(t.elapsed() < Duration::from_secs(5));
        assert_eq!(v["stdout"], "ok\n");
    }
}
