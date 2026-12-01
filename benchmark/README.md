# KalBi Dost — Windows Agent Arena (WAA)

[Windows Agent Arena](https://github.com/microsoft/WindowsAgentArena) Microsoft-un açıq mənbəli
sınağıdır: real Windows 11 virtual maşınında 150-dən çox tapşırıq (Notepad, Paint, Edge, Chrome,
VS Code, VLC, Fayl Explorer, Parametrlər…). Hər tapşırığın sonunda WAA nəticəni öz skripti ilə
yoxlayır (0 və ya 1), yekun bal — uğurlu tapşırıqların faizidir.

## Necə ölçürük

Adapter Dostun yerinə qərar verən ayrıca bot **deyil**:

1. VM-də **real KalBi Dost tətbiqi** (benchmark yığımı) quraşdırılır və sınaq hesabına qoşulur.
2. `dost_agent.py` tapşırığı Dosta adi istifadəçi kimi göndərir (`kalbi-dost` Edge funksiyası).
3. Dost işi VM-in özündə görür: UI Automation, Dost brauzeri, fayllar, terminal.
4. Dost cavabını `STATUS: DONE` və ya `STATUS: INFEASIBLE` sətri ilə bitirir; adapter WAA-ya
   `DONE` / `FAIL` qaytarır, qiyməti WAA verir.

Yəni ölçülən şey məhsulun özüdür: model, server, masaüstü tətbiqi birlikdə.

## Benchmark yığımı

Adi tətbiq riskli addımlarda (terminal, Explorer, Win+R…) **həmişə** təsdiq soruşur — sınaqda
düyməni basacaq adam yoxdur. Ona görə ayrıca yığım var:

- GitHub → Actions → **release** → Run workflow → **"Benchmark yığımı"** işarələ (publish YOX).
- Artifacts: `kalbi-dost-BENCHMARK-main` → `KalBi-Dost-Setup.exe`.
- Bu yığımda təsdiq pəncərəsi avtomatik "icazə ver" sayılır, yeniləmə söndürülüb.
  Qovluq sərhədləri, parol qadağası və təhlükəli sorğu qoruması **yenə işləyir**.
- Bu yığım **heç vaxt** buraxılışa və Store-a getmir (release.yml bunu bloklayır).
  Onu öz kompüterinə quraşdırma.

## Tələblər

- Linux və ya Windows + WSL2, Docker, KVM (WAA README → Pre-requisites).
- VM üçün ən azı 8 nüvə və 8 GB RAM (WAA standartı), diskdə ~40 GB (30 GB "golden image").
- Windows 11 Enterprise Evaluation ISO (~6 GB, Microsoft Evaluation Center).
- Sınaq üçün ayrıca KalBi hesabı və bot. Hesabın e-poçtunu Supabase-də
  `DOST_UNLIMITED_EMAILS` sirrinə əlavə et — yoxsa gündəlik limit sınağı yarıda kəsər.
- Açar: yalnız anon/publishable. **service_role HEÇ VAXT** (adapter onu rədd edir).

## Addımlar

```bash
# 1) WAA
git clone https://github.com/microsoft/WindowsAgentArena.git
cd WindowsAgentArena
pip install -r requirements.txt
# WAA README → "2. Prepare the Windows Arena Docker Image" və
# "3. Prepare the Windows 11 VM" (setup.iso → ./run-local.sh --prepare-image true)

# 2) Dost adapteri
export DOST_SUPABASE_URL=https://<layihə>.supabase.co
export DOST_SUPABASE_ANON_KEY=<anon açar>
export DOST_EMAIL=<sınaq hesabı>
export DOST_PASSWORD=<parol>
export DOST_BOT_ID=<botun id-si>
python /yol/kalbi-dost-desktop/benchmark/install_into_waa.py .
```

3) **Dostu VM-ə quraşdır.** VM-i interaktiv aç (`./run-local.sh --interactive true`), brauzerdə
`http://localhost:8006` ilə Windows ekranına daxil ol:
   - benchmark `KalBi-Dost-Setup.exe`-ni quraşdır;
   - sayt → Ayarlar → Cihazlarım → kodla qoş;
   - tətbiqdə istifadəçi qovluğunu (`C:\Users\Docker`) əlavə et və "Soruşmadan işlə"ni aç;
   - bir sınaq mesajı göndər ("Notepad-ı aç") — işləyirsə VM-i bağla.

   Diqqət: dəyişikliyin "golden image"-də qaldığını bir dəfə yoxla (VM-i yenidən aç, Dost
   tray-də görünməlidir). Qalmırsa, WAA README → Development-Tips (image-i yenidən qurmaq).

4) **Sınaq:**

```bash
./run-local.sh --agent dost
# hamısı əvəzinə bir neçə tapşırıq: WAA README → "--json-name" (test_custom.json)
```

5) **Nəticə:** `src/win-arena-container/client/results/...` — hər tapşırıqda `result.txt` (0/1)
və `traj.html` (addımlar). Yekun: `python show_result.py` (WAA client qovluğunda).

## Sürətli yoxlama (WAA-sız)

```bash
python dost_agent.py "Open Notepad and type hello"
```

Kompüterə qoşulu Dost tapşırığı icra edir, skript `DONE`/`FAIL` və cavabı çap edir.

## Qeydlər

- Bir tapşırığa vaxt: `DOST_TASK_TIMEOUT` (standart 1100 s; WAA limiti 1200 s).
- Uzun tapşırıqlar arxa planda gedir; adapter `dost_agent_tasks` bitənə qədər gözləyir.
- `STATUS` sətri yoxdursa nəticə ehtiyatla `FAIL` sayılır.
- `dost_config.json` parol saxlayır — git-ə əlavə etmə (.gitignore-da var).
