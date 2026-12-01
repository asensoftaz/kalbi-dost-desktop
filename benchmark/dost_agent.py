# -*- coding: utf-8 -*-
"""
KalBi Dost — Windows Agent Arena (WAA) adapteri.

NİYƏ belə qurulub: adapter Dostun yerinə qərar verən ayrıca bot DEYİL. Real KalBi Dost tətbiqi
(benchmark yığımı) WAA-nın Windows virtual maşınında quraşdırılır və hesaba qoşulur; adapter
tapşırığı Dosta adi istifadəçi kimi göndərir (kalbi-dost Edge funksiyası), Dost işi VM-in
özündə görür (UI Automation, brauzer, fayllar, terminal), adapter isə nəticəni gözləyib WAA-ya
"DONE" və ya "FAIL" qaytarır. Qiymətləndirməni WAA öz skripti ilə edir (env.evaluate).
Beləliklə ölçülən şey məhsulun özüdür — model + server + masaüstü tətbiqi birlikdə.

WAA interfeysi (src/win-arena-container/client/lib_run_single.py):
    agent.reset()
    response, actions, logs, computer_update_args = agent.predict(instruction, obs)
    actions içində "DONE" / "FAIL" / "WAIT" xüsusi əməllərdir (env.step onları özü emal edir).

Ayarlar (sirlər koda yazılmır) — mühit dəyişənlərindən, yoxdursa agent.py-ın yanındakı
dost_config.json-dan (NİYƏ fayl: WAA müştərisi Docker konteynerində işləyir və host-un mühit
dəyişənlərini görmür; client qovluğu isə konteynerə qoşulur — install_into_waa.py faylı yazır):
    DOST_SUPABASE_URL      — https://<layihə>.supabase.co
    DOST_SUPABASE_ANON_KEY — anon/publishable açar (service_role HEÇ VAXT)
    DOST_EMAIL, DOST_PASSWORD — sınaq hesabı (DOST_UNLIMITED_EMAILS-də olsun, gündəlik limit düşməsin)
    DOST_BOT_ID            — sınaq botunun id-si
    DOST_TASK_TIMEOUT      — bir tapşırığa saniyə (standart 1100; WAA limiti 1200)
"""
import datetime as _dt
import json
import logging
import os
import time
from typing import Dict, List, Optional, Tuple

import requests

logger = logging.getLogger("desktopenv.agent.dost")

# Dosta tapşırığın başında deyilir: bu sınaqdır, işi bu kompüterdə gör, sonda vəziyyəti yaz.
# Sona əlavə olunan sətir adapterin "bitdi / mümkün deyil" qərarı üçündür.
PREAMBLE = (
    "Benchmark task. Do it yourself on THIS computer (the one linked to you), step by step, "
    "without asking me questions — I cannot answer during the test. Prefer ui_tree / ui_click / ui_type "
    "for Windows apps and the Dost browser for websites. When you have finished, end your reply with the "
    "exact line STATUS: DONE. If the task is impossible or makes no sense on this computer, do nothing "
    "and end with STATUS: INFEASIBLE.\n\nTask: "
)
ACTIVE = ("running", "stopping")


class DostAgent:
    action_space = "code_block"  # yalnız DONE/FAIL/WAIT qaytarırıq; env bunları əvvəlcədən emal edir

    def __init__(self, timeout: Optional[int] = None):
        cfg = load_config()
        self.url = cfg["DOST_SUPABASE_URL"].rstrip("/")
        self.anon = cfg["DOST_SUPABASE_ANON_KEY"]
        self.email = cfg["DOST_EMAIL"]
        self.password = cfg["DOST_PASSWORD"]
        self.bot_id = cfg["DOST_BOT_ID"]
        self.timeout = int(timeout or cfg.get("DOST_TASK_TIMEOUT") or 1100)
        self.token: Optional[str] = None
        self.token_until = 0.0
        self.reset()

    # ── WAA interfeysi ──
    def reset(self) -> None:
        self.sent = False
        self.result: Optional[str] = None

    def predict(self, instruction: str, obs: Dict) -> Tuple[str, List[str], Dict, None]:
        logs: Dict = {"agent": "kalbi-dost"}
        if self.result is None:
            t0 = time.time()
            try:
                self.result, logs["reply"] = self._run(instruction)
            except Exception as e:  # şəbəkə və s. — tapşırıq uğursuz sayılır, sınaq dayanmır
                logger.exception("Dost xətası")
                logs["error"] = str(e)[:500]
                self.result = "FAIL_ERROR"
            logs["seconds"] = round(time.time() - t0, 1)
        logs["status"] = self.result
        # INFEASIBLE → FAIL (WAA "infeasible" tapşırıqlarda məhz FAIL gözləyir); xəta da FAIL
        action = "DONE" if self.result == "DONE" else "FAIL"
        return "", [action], logs, None

    # ── Dost API ──
    def _auth(self) -> str:
        if self.token and time.time() < self.token_until - 60:
            return self.token
        r = requests.post(
            f"{self.url}/auth/v1/token?grant_type=password",
            headers={"apikey": self.anon, "Content-Type": "application/json"},
            json={"email": self.email, "password": self.password},
            timeout=30,
        )
        r.raise_for_status()
        d = r.json()
        self.token = d["access_token"]
        self.token_until = time.time() + int(d.get("expires_in", 3600))
        return self.token

    def _h(self) -> Dict[str, str]:
        return {"apikey": self.anon, "Authorization": f"Bearer {self._auth()}", "Content-Type": "application/json"}

    def _rest(self, path: str):
        r = requests.get(f"{self.url}/rest/v1/{path}", headers=self._h(), timeout=30)
        r.raise_for_status()
        return r.json()

    def _run(self, instruction: str) -> Tuple[str, str]:
        sent_at = _dt.datetime.now(_dt.timezone.utc).isoformat()
        deadline = time.time() + self.timeout
        # Edge funksiyasının divar saatı ~150 s — cavab ondan tez gəlir (uzun iş arxa plana keçir)
        r = requests.post(
            f"{self.url}/functions/v1/kalbi-dost",
            headers=self._h(),
            json={"bot_id": self.bot_id, "text": PREAMBLE + instruction, "lang": "en", "tz": "UTC"},
            timeout=170,
        )
        if r.status_code >= 400:
            raise RuntimeError(f"chat {r.status_code}: {r.text[:300]}")
        reply = str((r.json().get("bot_message") or {}).get("content") or "")
        # Uzun tapşırıq başladısa — bitənə qədər gözlə, son mesajı oxu
        while time.time() < deadline:
            tasks = self._rest(
                f"dost_agent_tasks?bot_id=eq.{self.bot_id}&created_at=gte.{requests.utils.quote(sent_at)}"
                "&select=status,summary&order=created_at.desc&limit=1"
            )
            if not tasks or tasks[0]["status"] not in ACTIVE:
                break
            time.sleep(10)
        else:
            return "FAIL_TIMEOUT", reply
        msgs = self._rest(
            f"dost_messages?bot_id=eq.{self.bot_id}&role=eq.bot&created_at=gte.{requests.utils.quote(sent_at)}"
            "&select=content&order=created_at.desc&limit=1"
        )
        if msgs:
            reply = str(msgs[0].get("content") or reply)
        return parse_status(reply), reply


KEYS = ("DOST_SUPABASE_URL", "DOST_SUPABASE_ANON_KEY", "DOST_EMAIL", "DOST_PASSWORD", "DOST_BOT_ID", "DOST_TASK_TIMEOUT")


def load_config() -> Dict[str, str]:
    cfg: Dict[str, str] = {}
    f = os.path.join(os.path.dirname(os.path.abspath(__file__)), "dost_config.json")
    if os.path.isfile(f):
        with open(f, encoding="utf-8") as fh:
            cfg.update({k: str(v) for k, v in json.load(fh).items() if k in KEYS})
    cfg.update({k: os.environ[k] for k in KEYS if os.environ.get(k)})
    missing = [k for k in KEYS[:5] if not cfg.get(k)]
    if missing:
        raise RuntimeError("Dost adapteri: ayar yoxdur: " + ", ".join(missing))
    if "service_role" in cfg["DOST_SUPABASE_ANON_KEY"]:
        raise RuntimeError("service_role açarı qadağandır — anon/publishable açar lazımdır")
    return cfg


def parse_status(reply: str) -> str:
    """Dostun son cavabından vəziyyət. STATUS sətri yoxdursa — uğursuz sayılır (ehtiyatlı)."""
    tail = reply.strip().splitlines()[-3:] if reply.strip() else []
    for line in reversed(tail):
        s = line.strip().strip("*` ").upper()
        if s.startswith("STATUS:"):
            v = s.split(":", 1)[1].strip()
            if v.startswith("DONE"):
                return "DONE"
            if v.startswith("INFEASIBLE"):
                return "INFEASIBLE"
    return "FAIL_NO_STATUS"


if __name__ == "__main__":
    # Sürətli yoxlama (WAA-sız): python dost_agent.py "Open Notepad and type hello"
    import sys

    logging.basicConfig(level=logging.INFO)
    a = DostAgent()
    print(a.predict(" ".join(sys.argv[1:]) or "Open Notepad and type hello", {}))
