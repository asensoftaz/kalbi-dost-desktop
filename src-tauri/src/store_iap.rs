//! Microsoft Store abunəliyi (KalBi Dost Pro) — tətbiqdaxili alış.
//!
//! Axın (learn.microsoft.com → "Manage product entitlements from a service"):
//!   1) Sayt serverdən (kalbi-dost, store_action 'ms_ticket') "açar yaratmaq" biletini alır.
//!      Bilet yalnız Microsoft Store ID açarı yaratmağa yarayır — əsas server tokeni deyil.
//!   2) Sayt `store_purchase` komandasını çağırır: burada Store-un öz alış pəncərəsi açılır
//!      (StoreContext.RequestPurchaseAsync). Alış uğurludursa (və ya artıq alınıbsa)
//!      GetCustomerPurchaseIdAsync ilə açar yaradılır və sayta qaytarılır.
//!   3) Sayt açarı serverə göndərir (store_action 'ms_sync'), server Microsoft-dan abunəliyi
//!      yoxlayıb hesaba yazır. Yəni burada heç nə "Pro" elan olunmur — qərar serverindir.
//!
//! Niyə əsas pəncərəyə (sayta) açılır: alışı istifadəçi saytdakı düymə ilə başlayır və
//! nəticəni sayt göstərir. Açılan komandalar yalnız bu ikisidir (capabilities/store.json);
//! körpü komandaları (fayllar, təsdiq) əvvəlki kimi sayta bağlıdır. Ən pis halda saytdakı
//! zərərli kod Store-un alış pəncərəsini aça bilər — pulu yenə istifadəçi özü təsdiqləyir.
//!
//! Yalnız Store (MSIX) versiyasında işləyir: StoreContext paket kimliyi olmadan heç nə tapmır.

use serde::Serialize;
use tauri::AppHandle;

/// Satılan add-on-lar (Partner Center → KalBi Dost → Add-ons). Başqa Store ID qəbul edilmir:
/// sayt səhvən (və ya zərərli kodla) tamam başqa məhsulun alışını aça bilməsin.
const ALLOWED_PRODUCTS: [&str; 2] = ["9NTF3HRM599H", "9N5DQFQZ8PVT"];

#[derive(Serialize)]
pub struct PurchaseOut {
    /// succeeded | already | cancelled | network | server
    status: &'static str,
    /// Microsoft Store ID açarı (JWT) — yalnız alış uğurludursa və ya artıq alınıbsa
    key: Option<String>,
}

fn check_inputs(ticket: &str, uid: &str) -> Result<(), String> {
    // Bilet Entra ID tokenidir (bir neçə KB). Uzunluq həddi — qeyri-adi böyük mətnlə Store API-ni yükləməsinlər
    if ticket.len() < 20 || ticket.len() > 16_000 {
        return Err("bad_ticket".into());
    }
    // publisherUserId — Dost hesabının UUID-si (server açarda məhz bunu yoxlayır)
    let ok_uid = uid.len() == 36 && uid.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !ok_uid {
        return Err("bad_uid".into());
    }
    Ok(())
}

fn ensure_store() -> Result<(), String> {
    if crate::store::is_packaged() {
        Ok(())
    } else {
        // Saytdan yüklənən (NSIS) versiyada Store yoxdur — sayt bunu görüb başqa ödəniş yolunu göstərir
        Err("not_store".into())
    }
}

/// Abunəliyi alır və açarı qaytarır. `store_id` — ALLOWED_PRODUCTS-dan biri.
#[tauri::command]
pub async fn store_purchase(app: AppHandle, store_id: String, ticket: String, uid: String) -> Result<PurchaseOut, String> {
    ensure_store()?;
    check_inputs(&ticket, &uid)?;
    let store_id = store_id.trim().to_ascii_uppercase();
    if !ALLOWED_PRODUCTS.contains(&store_id.as_str()) {
        return Err("bad_product".into());
    }
    let status = imp::purchase(&app, &store_id).await?;
    let key = match status {
        // Artıq alınıbsa da açar lazımdır: istifadəçi başqa kompüterdə alıb, bu hesaba indi bağlayır
        "succeeded" | "already" => Some(imp::purchase_key(&app, &ticket, &uid).await?),
        _ => None,
    };
    Ok(PurchaseOut { status, key })
}

/// Yalnız açar (alışsız): "Alışı bərpa et" düyməsi və tətbiq açılanda səssiz yoxlama üçün.
#[tauri::command]
pub async fn store_key(app: AppHandle, ticket: String, uid: String) -> Result<String, String> {
    ensure_store()?;
    check_inputs(&ticket, &uid)?;
    imp::purchase_key(&app, &ticket, &uid).await
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::mpsc;
    use tauri::Manager;
    use windows::core::{Interface, HSTRING};
    use windows::Services::Store::{StoreContext, StorePurchaseStatus};
    use windows::Win32::UI::Shell::IInitializeWithWindow;

    /*
      StoreContext masaüstü tətbiqdə pəncərəyə bağlanmalıdır (IInitializeWithWindow) — yoxsa alış pəncərəsi
      açılmır (Microsoft: "Desktop Bridge-də StoreContext-i konfiqurasiya edin"). Pəncərə əsas pəncərədir.

      Niyə iki mərhələ: əməliyyat UI axınında başladılır (Store pəncərəsinin sahibi bu pəncərədir),
      nəticəni isə ayrıca axında gözləyirik (.join() bloklayır — UI axınında çağırılsa pəncərə donardı).
      IAsyncOperation Send-dir (windows-future), axınlar arası ötürmək olar.
    */
    fn start_on_ui<T, F>(app: &AppHandle, f: F) -> Result<mpsc::Receiver<Result<T, String>>, String>
    where
        T: Send + 'static,
        F: FnOnce(StoreContext) -> windows::core::Result<T> + Send + 'static,
    {
        let win = app.get_webview_window("main").ok_or("no_window")?;
        let hwnd = win.hwnd().map_err(|e| format!("hwnd: {e}"))?;
        // HWND xam göstəricidir (Send deyil) — ədəd kimi ötürüb UI axınında geri çeviririk
        let raw = hwnd.0 as isize;
        let (tx, rx) = mpsc::channel();
        app.run_on_main_thread(move || {
            let res = (|| -> windows::core::Result<T> {
                let ctx = StoreContext::GetDefault()?;
                let init: IInitializeWithWindow = ctx.cast()?;
                unsafe { init.Initialize(windows::Win32::Foundation::HWND(raw as *mut core::ffi::c_void))? };
                f(ctx)
            })();
            let _ = tx.send(res.map_err(|e| format!("store: {e}")));
        })
        .map_err(|e| format!("main_thread: {e}"))?;
        Ok(rx)
    }

    pub async fn purchase(app: &AppHandle, store_id: &str) -> Result<&'static str, String> {
        let id = HSTRING::from(store_id);
        let rx = start_on_ui(app, move |ctx| ctx.RequestPurchaseAsync(&id))?;
        tauri::async_runtime::spawn_blocking(move || -> Result<&'static str, String> {
            let op = rx.recv().map_err(|_| "store: no_reply".to_string())??;
            // İstifadəçi Store pəncərəsində ödəyənə və ya bağlayana qədər gözləyir
            let res = op.join().map_err(|e| format!("store: {e}"))?;
            let st = res.Status().map_err(|e| format!("store: {e}"))?;
            Ok(match st {
                StorePurchaseStatus::Succeeded => "succeeded",
                StorePurchaseStatus::AlreadyPurchased => "already",
                StorePurchaseStatus::NotPurchased => "cancelled",
                StorePurchaseStatus::NetworkError => "network",
                _ => "server",
            })
        })
        .await
        .map_err(|e| format!("join: {e}"))?
    }

    pub async fn purchase_key(app: &AppHandle, ticket: &str, uid: &str) -> Result<String, String> {
        let (t, u) = (HSTRING::from(ticket), HSTRING::from(uid));
        let rx = start_on_ui(app, move |ctx| ctx.GetCustomerPurchaseIdAsync(&t, &u))?;
        tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
            let op = rx.recv().map_err(|_| "store: no_reply".to_string())??;
            let key = op.join().map_err(|e| format!("store_key: {e}"))?.to_string();
            // Boş cavab: Store hesabına daxil olunmayıb və ya bilet rədd edilib
            if key.is_empty() {
                Err("store_key_empty".into())
            } else {
                Ok(key)
            }
        })
        .await
        .map_err(|e| format!("join: {e}"))?
    }
}

#[cfg(not(windows))]
mod imp {
    // Linux-da yalnız yoxlama yığımı üçün: Store yoxdur (ensure_store onsuz da əvvəl rədd edir)
    use super::*;
    pub async fn purchase(_app: &AppHandle, _store_id: &str) -> Result<&'static str, String> {
        Err("not_store".into())
    }
    pub async fn purchase_key(_app: &AppHandle, _ticket: &str, _uid: &str) -> Result<String, String> {
        Err("not_store".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_are_checked() {
        let t = "x".repeat(100);
        assert!(check_inputs(&t, "11111111-1111-1111-1111-111111111111").is_ok());
        assert_eq!(check_inputs("short", "11111111-1111-1111-1111-111111111111").unwrap_err(), "bad_ticket");
        assert_eq!(check_inputs(&t, "not-a-uuid").unwrap_err(), "bad_uid");
        assert_eq!(check_inputs(&t, "11111111-1111-1111-1111-11111111111z").unwrap_err(), "bad_uid");
        assert!(check_inputs(&"x".repeat(20_000), "11111111-1111-1111-1111-111111111111").is_err());
    }

    #[test]
    fn only_our_products() {
        assert!(ALLOWED_PRODUCTS.contains(&"9NTF3HRM599H"));
        assert!(ALLOWED_PRODUCTS.contains(&"9N5DQFQZ8PVT"));
        assert!(!ALLOWED_PRODUCTS.contains(&"9WZDNCRFJ3TJ"));
    }
}
