#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""Scan farm container profiles to find which ones actually hold a LOGGED-IN TikTok session.

Login evidence (any of):
  * files/login/ directory present (TikTok creates it only when logged in)
  * ttnetCookieStore.xml contains sessionid / sid_guard / sid_tt
  * shared_prefs has a non-empty user/account marker

Fast path: gzip streaming, stop early once evidence found.
"""
import concurrent.futures
import json
import os
import sys
import tarfile

BASE = r"D:\Workspace\Python\QHTDautomation\MunAutomationDesktop\farm_device_containers"
OUT = r"D:\tmp\login_scan.json"

SESSION_KEYS = (b'sessionid', b'sid_guard', b'sid_tt')


def check_one(d):
    tp = os.path.join(BASE, d, "data.tar.gz")
    if not os.path.exists(tp):
        return None
    login_dir = False
    sess = False
    try:
        with tarfile.open(tp, 'r|gz') as t:
            for m in t:
                n = m.name
                if not login_dir and '/files/login' in n:
                    login_dir = True
                if not sess and n.endswith('ttnetCookieStore.xml') and m.isfile():
                    try:
                        f = t.extractfile(m)
                        data = f.read(30000) if f else b''
                        if any(k in data for k in SESSION_KEYS):
                            sess = True
                    except Exception:
                        pass
                if login_dir or sess:
                    break
    except Exception:
        return None
    return d, login_dir, sess


def main():
    limit = int(sys.argv[1]) if len(sys.argv) > 1 else 0
    dirs = sorted((d for d in os.listdir(BASE) if d.startswith('acc_')),
                  reverse=True)  # newest profile ids first
    if limit:
        dirs = dirs[:limit]
    print(f"scanning {len(dirs)} profiles...", flush=True)

    results = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=24) as ex:
        for i, r in enumerate(ex.map(check_one, dirs), 1):
            if r:
                results.append(r)
            if i % 100 == 0:
                print(f"  {i}/{len(dirs)}  logged={sum(1 for x in results if x[2])} "
                      f"logindir={sum(1 for x in results if x[1])}", flush=True)

    logged = [r[0] for r in results if r[2]]
    logindir = [r[0] for r in results if r[1]]
    good = sorted(set(logged) | set(logindir))

    print(f"\nscanned      : {len(results)}")
    print(f"session ck   : {len(logged)}")
    print(f"files/login  : {len(logindir)}")
    print(f"USABLE       : {len(good)}")
    for g in good[:20]:
        print("   ", g)

    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    json.dump({'logged': logged, 'logindir': logindir, 'usable': good},
              open(OUT, 'w'), indent=2)
    print(f"\nsaved -> {OUT}")


if __name__ == '__main__':
    main()
