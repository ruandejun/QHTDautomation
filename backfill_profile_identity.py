#!/usr/bin/env python
# -*- coding: utf-8 -*-
"""
Backfill unique android_id + ssaid into every farm container profile.

Problem found live on 2026-10-27:
  - 1600 profiles but only 1531 distinct android_id (one ID shared by 22 profiles)
  - ssaid empty in 1600/1600 -> set_ssaid() branch never executed on switch,
    so every profile presented the SAME SSAID to TikTok.

This script assigns a deterministic-but-unique (android_id, ssaid) pair per
profile directory. Deterministic = sha256(profile_dir_name) so re-running the
script is idempotent and the same profile always keeps its own identity.

Usage:
  python backfill_profile_identity.py --dry-run     # report only
  python backfill_profile_identity.py --apply       # write meta.json files
"""
import argparse
import hashlib
import json
import os
import shutil
import sys

BASE = r"D:\Workspace\Python\QHTDautomation\MunAutomationDesktop\farm_device_containers"
SALT = "qhtd-identity-v1"


def derive(profile_name: str, tag: str) -> str:
    """Stable 16-hex identity per (profile, tag)."""
    h = hashlib.sha256(f"{SALT}|{tag}|{profile_name}".encode()).hexdigest()
    return h[:16]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--apply", action="store_true", help="write changes")
    ap.add_argument("--dry-run", action="store_true", help="report only")
    ap.add_argument("--base", default=BASE)
    args = ap.parse_args()

    if not os.path.isdir(args.base):
        sys.exit(f"container dir not found: {args.base}")

    dirs = sorted(d for d in os.listdir(args.base)
                  if d.startswith("acc_") and os.path.isdir(os.path.join(args.base, d)))

    used_aid = {}
    used_ssaid = {}
    changed_aid = changed_ssaid = skipped_bad = 0
    dup_before = {}

    # first pass: inventory
    metas = {}
    for d in dirs:
        mp = os.path.join(args.base, d, "meta.json")
        if not os.path.exists(mp):
            skipped_bad += 1
            continue
        try:
            m = json.load(open(mp, encoding="utf-8"))
        except Exception:
            skipped_bad += 1
            continue
        metas[d] = m
        dup_before.setdefault(m.get("android_id", ""), []).append(d)

    collisions = {k: v for k, v in dup_before.items() if len(v) > 1 and k}
    print(f"profiles scanned      : {len(metas)}")
    print(f"missing/bad meta.json : {skipped_bad}")
    print(f"android_id collisions : {len(collisions)} groups "
          f"covering {sum(len(v) for v in collisions.values())} profiles")
    print(f"ssaid empty           : {sum(1 for m in metas.values() if not m.get('ssaid'))}")

    # second pass: assign unique identities
    for d, m in metas.items():
        # unique android_id: derive, re-derive with counter if it collides
        aid = derive(d, "aid")
        n = 0
        while aid in used_aid and used_aid[aid] != d:
            n += 1
            aid = derive(d, f"aid{n}")
        used_aid[aid] = d

        ss = derive(d, "ssaid")
        n = 0
        while ss in used_ssaid and used_ssaid[ss] != d:
            n += 1
            ss = derive(d, f"ssaid{n}")
        used_ssaid[ss] = d

        old_aid = m.get("android_id", "")
        old_ss = m.get("ssaid", "")
        if old_aid != aid:
            changed_aid += 1
            m["android_id"] = aid
        if old_ss != ss:
            changed_ssaid += 1
            m["ssaid"] = ss

        if args.apply and (old_aid != aid or old_ss != ss):
            mp = os.path.join(args.base, d, "meta.json")
            shutil.copy2(mp, mp + ".bak_identity")
            with open(mp, "w", encoding="utf-8") as f:
                json.dump(m, f, ensure_ascii=False, indent=2)

    print(f"\nandroid_id changed    : {changed_aid}")
    print(f"ssaid changed         : {changed_ssaid}")
    print(f"unique android_id     : {len(used_aid)}")
    print(f"unique ssaid          : {len(used_ssaid)}")

    if args.apply:
        print("\nAPPLIED (meta.json written, .bak_identity backups created)")
    else:
        print("\nDRY RUN - nothing written. Re-run with --apply")


if __name__ == "__main__":
    main()
