#!/usr/bin/env python3
"""Refresh named cards in phase's integration card fixture, without the full
card-data pipeline.

    python3 <spec dir>/.refresh-fixture-cards.py "Bumi's Feast Lecture" [more names...]

Run it from the root of a phase checkout after a parser change, naming the
cards whose parse changed (the PR's parse-diff lists them). It builds oracle-gen
in the dev profile (minutes, where `scripts/gen-card-data.sh` spends ~20 on an
optimized build and all 36,000 cards), generates only the named cards, and
replaces their records in `crates/engine/tests/fixtures/integration_cards/`.
Every other record is left byte-for-byte as it is.

Each named card is written with its sibling faces (records sharing its
`scryfall_oracle_id`), as `scripts/gen-test-fixture.py` selects them. A name not
yet in the fixture is added.

Generating a subset gives the same records as the full export, with one
exception: a card that copies another card by name (Garth One-Eye) needs the
named cards in the same run, or its copy is recorded as
`copy_by_name_unmaterializable`. The script adds the names of a card-name choice
by itself; pass any other card such a copy needs with `--with NAME`, which
generates the card without writing it.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

GAP_MARKER = "copy_by_name_unmaterializable"
# Linux rejects a single argument over 128 KiB; stay well under it.
MAX_FILTER_BYTES = 100_000
# The dev-profile parser recurses deeper than the default thread stack allows.
STACK_BYTES = str(256 * 1024 * 1024)


def repo_root() -> Path:
    out = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True, check=True
    )
    return Path(out.stdout.strip())


def ensure_mtgjson(root: Path) -> None:
    if (root / "data/mtgjson/AtomicCards.json").is_file():
        return
    seed = root.parent / ".setup-mtgjson.sh"
    if seed.is_file():
        env = dict(os.environ, AIWC_WORKTREE=str(root))
        subprocess.run(["sh", str(seed)], cwd=root, env=env, check=True)
    if not (root / "data/mtgjson/AtomicCards.json").is_file():
        sys.exit(
            "error: data/mtgjson/AtomicCards.json is missing; run "
            "scripts/gen-card-data.sh once to download MTGJSON"
        )


def build_oracle_gen(root: Path) -> Path:
    print("Building oracle-gen (dev profile)...", flush=True)
    subprocess.run(
        ["cargo", "build", "--features", "cli", "--bin", "oracle-gen"], cwd=root, check=True
    )
    target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    if not target.is_absolute():
        target = root / target
    return target / "debug/oracle-gen"


def generate(root: Path, binary: Path, names: set[str]) -> dict[str, dict]:
    """Run oracle-gen on every card whose name contains one of `names`."""
    filter_arg = "|".join(sorted(names))
    if len(filter_arg.encode()) > MAX_FILTER_BYTES:
        sys.exit("error: too many card names for one run; refresh them in smaller groups")
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / "card-data.json"
        env = dict(os.environ, RUST_MIN_STACK=STACK_BYTES)
        result = subprocess.run(
            [str(binary), "data", "--filter", filter_arg, "--output", str(out)],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
        )
        if result.returncode != 0:
            sys.stderr.write(result.stdout + result.stderr)
            sys.exit(f"error: oracle-gen exited with {result.returncode}")
        return json.loads(out.read_text(encoding="utf-8"))


def card_name_options(node: object) -> set[str]:
    """Every name offered by a card-name choice anywhere in `node`."""
    found: set[str] = set()
    if isinstance(node, dict):
        options = node.get("CardName", {})
        if isinstance(options, dict) and isinstance(options.get("options"), list):
            found.update(n.lower() for n in options["options"] if isinstance(n, str))
        for value in node.values():
            found |= card_name_options(value)
    elif isinstance(node, list):
        for value in node:
            found |= card_name_options(value)
    return found


def has_gap(card: object) -> bool:
    return GAP_MARKER in json.dumps(card)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("cards", nargs="+", help="card names to refresh in the fixture")
    parser.add_argument(
        "--with",
        dest="context",
        action="append",
        default=[],
        metavar="NAME",
        help="also generate this card, without writing it (for copy-by-name)",
    )
    args = parser.parse_args()

    root = repo_root()
    sys.path.insert(0, str(root / "scripts/lib"))
    import fixture_shards  # noqa: E402  (lives in the phase checkout)

    fixture_dir = root / "crates/engine/tests/fixtures/integration_cards"
    if not fixture_dir.is_dir():
        sys.exit(f"error: {fixture_dir} not found; run this from a phase checkout")

    wanted = {name.strip().lower() for name in args.cards}
    names = wanted | {name.strip().lower() for name in args.context}
    ensure_mtgjson(root)
    binary = build_oracle_gen(root)
    export = generate(root, binary, names)

    # A copy-by-name needs every card it can name in the same run.
    needed = set()
    for key in wanted & set(export):
        if has_gap(export[key]):
            needed |= card_name_options(export[key])
    if needed - names:
        names |= needed
        print(f"Adding {len(needed)} card name(s) a copy-by-name refers to, and rerunning")
        export = generate(root, binary, names)

    missing = sorted(wanted - set(export))
    if missing:
        sys.exit(f"error: oracle-gen produced no card named: {', '.join(missing)}")

    by_oracle: dict[str, list[str]] = {}
    for key, card in export.items():
        oid = card.get("scryfall_oracle_id")
        if oid:
            by_oracle.setdefault(oid, []).append(key)
    selected: set[str] = set()
    for key in wanted:
        selected.add(key)
        oid = export[key].get("scryfall_oracle_id")
        if oid:
            selected.update(by_oracle[oid])

    fixture = fixture_shards.parse_shards(fixture_shards.read_shards(fixture_dir))
    problems = []
    for key in sorted(selected):
        old = fixture.get(key)
        if old and old.get("scryfall_oracle_id") != export[key].get("scryfall_oracle_id"):
            problems.append(f"{key}: generated a different card than the fixture holds")
        if has_gap(export[key]) and not (old and has_gap(old)):
            problems.append(
                f"{key}: its copy-by-name could not be resolved; pass the copied "
                "card(s) with --with NAME"
            )
    if problems:
        sys.exit("error: fixture not changed\n  " + "\n  ".join(problems))

    for key in sorted(selected):
        old = fixture.get(key)
        if old == export[key]:
            # Equal as JSON; keep the committed record (and its key order) as is.
            print(f"unchanged: {key}")
            continue
        fixture[key] = export[key]
        print(f"{'added' if old is None else 'updated'}: {key}")
    fixture_shards.write_shards(fixture_dir, fixture_shards.render_shards(fixture))
    return 0


if __name__ == "__main__":
    sys.exit(main())
