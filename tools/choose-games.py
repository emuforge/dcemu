#!/usr/bin/env python3
# Makes apps/dcemu-lab/games.tsv from what `dcemu-lab identify FOLDER` prints
# for a Sega Dreamcast disc library, applying dcemu's retail curation rules:
# - Licensed retail Sega Dreamcast releases only (no unlicensed, homebrew,
#   demos, trials, taikenban, kiosk/tentou discs, promos, betas, prototypes,
#   samples, bonus/omake/movie/music MIL-CD discs, browsers, passports,
#   magazine discs, cheat/boot discs, or later re-releases).
# - Deduplicates identical IP.BIN SHA-1 keys (keeping the canonical region/name).
# - Preserves all retail regions and multi-disc releases under one title id.
#
#   tools/choose-games.py IDENTIFIED.tsv apps/dcemu-lab/games.tsv KEPT_NAMES.txt
#
# A title's id and its releases never change once published: run this only for
# a new list, and add releases by hand afterwards.
import re
import sys
import unicodedata

HEADER = """\
# The releases that the lab runs (forge-sweep's games.rs has the format), for the Sega Dreamcast.
# What identifies a game is the lowercase SHA-1 of its 256-byte IP.BIN header (`dcemu-lab identify`).
# Retail licensed Sega Dreamcast releases only (guides/rules.md): prototypes, betas, demos,
# trials, taikenban, kiosk/promotional discs, magazine discs, browsers, passports, MIL-CD
# music/cheat discs, unlicensed/homebrew discs, bonus/movie/download discs, and re-releases
# are excluded.
# Made from the owner's disc library by tools/choose-games.py. It has no game data.
"""

OUT_TAG = re.compile(
    r"^(Unl|Demo.*|Taikenban.*|Tentou.*|Beta.*|Proto.*|Possible Proto|Sample|Promo|"
    r"Trial.*|Movie Disk|Video ROM|Omake Disc|Message Disc|Present Disc|Special Disk|"
    r"Tokubetsu Omake.*|Tokubetsu Taikenban|Tokyo Game Show.*|Shenmue Passport|"
    r"@barai|Pelican Accessories|128bit SSL.*|Rerelease|RE|MilCD|Moto|"
    r"Final Version|Famitsu Tokubetsuban|Tokubetsuban|Not for Resale|Homebrew|"
    r"Pirate|Aftermarket|\d{4}-\d\d-\d\d)$",
    re.I,
)

NOT_GAME_RE = re.compile(
    r"(Dream\s?Passport|Dreamkey|Web Browser|Internet Browser|PlanetWeb|Dreamon|"
    r"Generator Vol|Official.*Dreamcast Magazine|Dreamcast Express|Dreamcast Preview|"
    r"Dreamcast Promotion|Dreamcast Middleware|Dreamcast System-Disc|Dreamcast VM Data|"
    r"Dorimaga|Movie Collection|Movie Disc|Demo Movie|SegaKara|Dreameye|Visual Park|"
    r"Action Replay|GameShark|CodeBreaker|Bleemcast|Cheats|Import Enabler|"
    r"Equalizer|Boot Disc|Utopia|Broadband Passport|AM2 of CRI|"
    r"Todoroki Taichou no Himitsu|Preview Disc|Promotion Disc|Sampler|Taikenban|"
    r"Karat DC|Planet DC|Hello Kitty no Otonaru Mail|Sakura Taisen Kinematron|"
    r"Drama Download Disc|Download Disc|Test Operation Disc|Trial Edition|The Trial|"
    r"Microsoft WebTV|Dream Preview|Seaman Esa Disc|Virtua Fighter 4 Passport|"
    r"Virtua Fighter History|Imakoso!! Dreamcast|Capcom Taisen Fan Disc|"
    r"Motte ke! Minige|Art Palette|What's Shenmue|Newpowered Generation|"
    r"Premium Disc|Kuuzokuban|Third Window|Pro Yakyuu Team o Tamesou|"
    r"Pro Yakyuu Team de Asobou.*Tokubetsuban|Project Berkley|"
    r"Checkicco no Miru CD|Hang the DJ|Original Sound Track|Theme Music|"
    r"Pure Songs and Pictures)",
    re.I,
)

REGIONS = {
    "USA", "Europe", "Japan", "World", "UK", "United Kingdom", "Australia",
    "France", "Germany", "Spain", "Italy", "Brazil", "Korea", "Asia",
    "Taiwan", "China", "Hong Kong", "Portugal", "Netherlands", "Sweden",
    "Canada", "India",
}

REGION_PRIORITY = [
    "usa", "world", "europe", "uk", "united-kingdom", "australia",
    "japan", "france", "germany", "spain", "italy", "taiwan", "brazil", "korea",
]

LANGUAGES = re.compile(
    r"^([A-Z][a-z](-[A-Z]{2,3})?)([,+]([A-Z][a-z](-[A-Z]{2,3})?))*$"
)


def slug(s: str) -> str:
    s = unicodedata.normalize("NFKD", s).encode("ascii", "ignore").decode().replace("'", "")
    return re.sub(r"[^a-z0-9]+", "-", s.lower()).strip("-")


def fit(name: str, most: int = 120) -> str:
    if len(name) <= most:
        return name
    cuts = [name[: most + 1].rsplit(sep, 1)[0] for sep in (" + ", " - ") if sep in name[: most + 1]]
    if not cuts and " " in name[: most + 1]:
        cuts = [name[: most + 1].rsplit(" ", 1)[0]]
    return max(cuts, key=len).rstrip() if cuts else name[:most]


def display(t: str) -> str:
    parts = t.split(" - ")
    m = re.match(r"^(.*), (The|A|An|Les|La|Le|Die|Der|Das|El|Il)$", parts[0])
    if m:
        parts[0] = f"{m.group(2)} {m.group(1)}"
    return fit(" - ".join(parts))


def region_rank(region: str) -> int:
    parts = [slug(p.strip()) for p in region.split(",") if p.strip()]
    best = len(REGION_PRIORITY)
    for p in parts:
        if p in REGION_PRIORITY:
            best = min(best, REGION_PRIORITY.index(p))
    return best


def read_identified(path: str):
    with open(path, encoding="utf-8", errors="replace") as f:
        raw = f.read()
    records = []
    buf = ""
    for line in raw.splitlines():
        if re.match(r"^[0-9a-f]{40}\t", line):
            if buf:
                records.append(buf)
            buf = line
        elif buf:
            buf += " " + line
    if buf:
        records.append(buf)

    for rec in records:
        parts = rec.split("\t")
        if len(parts) < 7:
            continue
        sha = parts[0].strip().lower()
        ver = parts[1].strip()
        prod = parts[2].strip()
        area = parts[3].strip()
        boot = parts[4].strip()
        fname = parts[-1].strip()
        yield sha, ver, prod, area, boot, fname


def strip_ext(fname: str) -> str:
    for ext in (".chd", ".gdi", ".cdi", ".cue", ".iso", ".zip"):
        if fname.lower().endswith(ext):
            return fname[: -len(ext)]
    return fname


def main() -> None:
    if len(sys.argv) != 4:
        sys.exit("usage: choose-games.py IDENTIFIED.tsv OUTPUT.tsv KEPT_NAMES.txt")

    candidates = []
    left = []

    for sha, ver, prod, area, boot, fname in read_identified(sys.argv[1]):
        stem = strip_ext(fname)
        tags = re.findall(r"\(([^)]*)\)", stem)
        title = re.split(r" \(", stem, maxsplit=1)[0].strip()

        why = None
        if "[BIOS]" in stem.upper():
            why = "bios"
        elif re.search(r"\[[bhoptf]\d*\]", stem, re.I):
            why = "bad dump"
        elif prod.startswith("HDR-0030") or boot == "1MILSFD.BIN" or boot.startswith("WWW"):
            why = "mil-cd / cheat disc"
        elif prod in ("HKT-0900", "Segapowerd"):
            why = "system / magazine disc"
        else:
            bad = [t for t in tags if OUT_TAG.match(t.strip()) or any(OUT_TAG.match(p.strip()) for p in t.split(","))]
            if bad:
                why = bad[0]
            elif NOT_GAME_RE.search(title) or NOT_GAME_RE.search(stem):
                why = "not a retail game"

        if why:
            left.append((fname, why))
            continue

        region = next(
            (t for t in tags if all(r.strip() in REGIONS for r in t.split(","))),
            "",
        )
        if not region:
            if "U" in area:
                region = "USA"
            elif "E" in area:
                region = "Europe"
            elif "J" in area:
                region = "Japan"
            else:
                region = "World"

        disp = display(title)
        tid = slug(disp)
        if not tid:
            left.append((fname, "empty slug"))
            continue

        candidates.append((sha, tid, disp, region, tags, fname))

    # Deduplicate identical IP.BIN SHA-1 keys, keeping the best canonical entry.
    by_sha: dict[str, tuple] = {}
    for item in candidates:
        sha, tid, disp, region, tags, fname = item
        has_lang = any(LANGUAGES.match(t) for t in tags)
        has_rev = any(re.match(r"^Rev\s", t, re.I) for t in tags)
        # Prefer primary region, explicit Rev tag, explicit language tag, shorter canonical name
        score = (region_rank(region), 0 if has_rev else 1, 0 if has_lang else 1, len(fname), fname)
        if sha in by_sha:
            prev_score, prev_item = by_sha[sha]
            if score < prev_score:
                left.append((prev_item[5], f"same ip.bin sha1 as {fname}"))
                by_sha[sha] = (score, item)
            else:
                left.append((fname, f"same ip.bin sha1 as {prev_item[5]}"))
        else:
            by_sha[sha] = (score, item)

    # Ensure every release sharing a title id uses the exact same display name.
    # Pick the best display name per title id (preferring USA/Europe canonical casing).
    best_name: dict[str, tuple[tuple, str]] = {}
    for _, item in by_sha.values():
        sha, tid, disp, region, tags, fname = item
        nscore = (region_rank(region), len(disp), disp)
        if tid not in best_name or nscore < best_name[tid][0]:
            best_name[tid] = (nscore, disp)

    rows = []
    for _, item in by_sha.values():
        sha, tid, _, region, tags, fname = item
        disp = best_name[tid][1]
        extra = [t for t in tags if t != region and not LANGUAGES.match(t)]
        rel_parts = [slug(region)] + [slug(t) for t in extra] + [sha[:8]]
        rel = "-".join(filter(None, rel_parts))
        if len(rel) > 64:
            rel = "-".join(filter(None, [slug(region), sha[:8]]))
        rows.append((sha, tid, rel, disp, fname))

    # Enforce forge-sweep limits: id <= 64 chars, len(f"{id}-{release}") < 90.
    longest: dict[str, int] = {}
    for _, tid, rel, _, _ in rows:
        longest[tid] = max(longest.get(tid, 0), len(rel))
    short: dict[str, str] = {}
    used_short: set[str] = set()
    for tid, rel_len in sorted(longest.items()):
        max_len = min(64, 89 - 1 - rel_len)
        cut = tid if len(tid) <= max_len else tid[: max_len + 1].rsplit("-", 1)[0]
        if not cut:
            cut = tid[:max_len]
        if cut in used_short:
            idx = 2
            while f"{cut[: max_len - 3]}-{idx}" in used_short:
                idx += 1
            cut = f"{cut[: max_len - 3]}-{idx}"
        used_short.add(cut)
        short[tid] = cut

    rows = [(sha, short[tid], rel, disp, fname) for sha, tid, rel, disp, fname in rows]
    rows.sort(key=lambda r: (r[1], r[2]))

    with open(sys.argv[2], "w", encoding="utf-8") as f:
        f.write(HEADER)
        for sha, tid, rel, disp, _ in rows:
            f.write(f"{sha}\t{tid}\t{rel}\t{disp}\t\t\t\n")

    with open(sys.argv[3], "w", encoding="utf-8") as f:
        for _, tid, rel, _, fname in rows:
            f.write(f"dreamcast\t{tid}\t{rel}\t{fname}\n")
        for fname, why in sorted(left):
            f.write(f"left out\t{why}\t{fname}\n")

    unique_titles = len({r[1] for r in rows})
    print(f"kept {len(rows)} releases across {unique_titles} titles; left out {len(left)}")
    reasons: dict[str, int] = {}
    for _, why in left:
        if why.startswith("same ip.bin sha1"):
            k = "duplicate ip.bin sha1"
        elif why and why[0].isdigit():
            k = "dated"
        else:
            k = why.lower()
        reasons[k] = reasons.get(k, 0) + 1
    print("left out by reason:", sorted(reasons.items(), key=lambda x: -x[1])[:20])


if __name__ == "__main__":
    main()
