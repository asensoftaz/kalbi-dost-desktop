# -*- coding: utf-8 -*-
"""
Dost adapterini Windows Agent Arena qovluğuna quraşdırır (təkrar işə salmaq təhlükəsizdir).

    python install_into_waa.py /yol/WindowsAgentArena

Nə edir:
  1) dost_agent.py → src/win-arena-container/client/mm_agents/dost/agent.py
  2) client/run.py-a "--agent_name dost" seçimini əlavə edir (navi/claude kimi).
  3) DOST_* mühit dəyişənləri verilibsə — mm_agents/dost/dost_config.json yazır (konteyner
     host-un mühit dəyişənlərini görmür, client qovluğu isə konteynerə qoşulur).
NİYƏ yamaq skripti: WAA-nın run.py-ı agentləri adla seçir; faylı əl ilə redaktə etmək səhvə açıqdır.
"""
import json
import os
import shutil
import sys
from pathlib import Path

ANCHOR = '    elif cfg_args["agent_name"] == "claude":'
BLOCK = (
    '    elif cfg_args["agent_name"] == "dost":\n'
    '        # KalBi Dost: real tətbiq VM-də işləyir, adapter tapşırığı ona göndərir (benchmark/README.md)\n'
    '        from mm_agents.dost.agent import DostAgent\n'
    '        agent = DostAgent()\n'
)


def main(root: str) -> None:
    client = Path(root) / "src" / "win-arena-container" / "client"
    run = client / "run.py"
    if not run.is_file():
        sys.exit(f"run.py tapılmadı: {run}")
    dst = client / "mm_agents" / "dost"
    dst.mkdir(parents=True, exist_ok=True)
    (dst / "__init__.py").touch()
    shutil.copyfile(Path(__file__).with_name("dost_agent.py"), dst / "agent.py")
    src = run.read_text(encoding="utf-8")
    if 'cfg_args["agent_name"] == "dost"' in src:
        print("run.py artıq yamanıb")
    elif ANCHOR not in src:
        sys.exit("run.py-da gözlənilən yer tapılmadı (WAA versiyası dəyişib) — README-dəki əl ilə addımı edin")
    else:
        run.write_text(src.replace(ANCHOR, BLOCK + ANCHOR, 1), encoding="utf-8")
        print("run.py yamandı")
    keys = ("DOST_SUPABASE_URL", "DOST_SUPABASE_ANON_KEY", "DOST_EMAIL", "DOST_PASSWORD", "DOST_BOT_ID", "DOST_TASK_TIMEOUT")
    cfg = {k: os.environ[k] for k in keys if os.environ.get(k)}
    if cfg:
        if "service_role" in cfg.get("DOST_SUPABASE_ANON_KEY", ""):
            sys.exit("service_role açarı qadağandır — anon/publishable açar verin")
        f = dst / "dost_config.json"
        f.write_text(json.dumps(cfg, indent=2), encoding="utf-8")
        try:
            os.chmod(f, 0o600)  # parol var — yalnız sahib oxusun
        except OSError:
            pass
        print("Ayarlar yazıldı:", f, "(", ", ".join(sorted(cfg)), ")")
    else:
        print("DOST_* mühit dəyişənləri yoxdur — dost_config.json-u özünüz yaradın (README)")
    print("Hazırdır:", dst / "agent.py")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    main(sys.argv[1])
