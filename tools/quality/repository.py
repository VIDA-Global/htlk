"""Check the tracked working tree, Cargo boundaries and new Rust exceptions."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import re
import subprocess
import tomllib

from structure import PARSER, descendants


LAYERS = {
    "htlk": {"htlk-compiler", "htlk-runtime"},
    "htlk-compiler": {"htlk-analyzer", "htlk-executable"},
    "htlk-runtime": {"htlk-analyzer", "htlk-executable"},
    "htlk-analyzer": {"htlk-executable"},
    "htlk-executable": set(),
}
VERBATIM = {"THIRD_PARTY_LICENSES", "crates/htlk-analyzer/assets/mcp-2025-11-25.schema.json"}


def architecture(packages):
    names = {p["name"] for p in packages}
    if names != LAYERS.keys():
        raise ValueError(f"Update crate boundaries for {names ^ LAYERS.keys()}")
    edges = set()
    for package in packages:
        name = package["name"]
        for dep in package["dependencies"]:
            target = dep["name"]
            if target not in names and "path" not in dep:
                continue
            if dep["kind"] == "dev" and name == "htlk" and target in LAYERS["htlk-compiler"]:
                continue
            if target not in LAYERS[name]:
                raise ValueError(f"Forbidden dependency: {name} -> {target}")
            edges.add((name, target))
    return edges


def unique_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key {key}")
        result[key] = value
    return result


def check_text(path, text):
    if path in VERBATIM:
        return
    if text.startswith("\ufeff") or "\r" in text or "\0" in text:
        raise ValueError("expected UTF-8 text without BOM, NUL or CR")
    if text and (not text.endswith("\n") or text.endswith("\n\n")):
        raise ValueError("expected one final newline")
    for number, line in enumerate(text.split("\n"), 1):
        if line.endswith((" ", "\t")):
            raise ValueError(f"{number}: trailing whitespace")
        if re.match(r"^(?:<{7}|>{7}|={7})(?: |$)", line):
            raise ValueError(f"{number}: unresolved conflict marker")
    if path.endswith(".json"):
        json.loads(text, object_pairs_hook=unique_keys)
    if path.endswith(".toml"):
        tomllib.loads(text)


def exceptions(source):
    """Count by attribute and attached declaration, not by line or aggregate count."""
    root = PARSER.parse(source).root_node
    for item in descendants(root):
        if item.type not in ("attribute_item", "inner_attribute_item"):
            continue
        attr = item.named_children[0].text.decode()
        if not re.match(r"(?:cfg_attr\(.*\b)?(?:allow|expect|ignore)\b", attr, re.S):
            continue
        target = item.next_named_sibling
        while target and target.type in ("attribute_item", "line_comment", "block_comment"):
            target = target.next_named_sibling
        name = target and target.child_by_field_name("name")
        yield (item.type, attr, name.text if name else None)


def check_exceptions(before, after):
    added = Counter(exceptions(after)) - Counter(exceptions(before))
    for (kind, attr, _), count in added.items():
        # Rust reports unfulfilled expectations when the suppressed lint disappears.
        match = re.fullmatch(
            r'expect\s*\(\s*(?:clippy::)?(\w+),\s*reason\s*=\s*"([^"]+)"\s*,?\s*\)', attr
        )
        groups = {"all", "warnings", "unused", "style", "correctness", "complexity", "perf", "suspicious"}
        if kind == "attribute_item" and match and match[1] not in groups and match[2].strip():
            continue
        raise ValueError(f"{count} new {attr}: use a narrow #[expect(lint, reason = \"...\")]")


def git(*args):
    return subprocess.check_output(["git", *args])


def check_files(base):
    original = set(git("ls-tree", "-rz", "--name-only", base).decode().split("\0"))
    changed = set(git("diff", "--name-only", "-z", base, "--", "*.rs").decode().split("\0"))
    seen = {}
    for name in git("ls-files", "-z").decode().split("\0")[:-1]:
        path = Path(name)
        try:
            previous = seen.setdefault(name.casefold(), name)
            if previous != name:
                raise ValueError(f"case collision with {previous}")
            if path.is_symlink() or not path.is_file():
                raise ValueError("expected regular file")
            if re.search(r'[<>:"\\|?*\x00-\x1f]', name) or path.name in {".DS_Store", "Thumbs.db"}:
                raise ValueError("nonportable path or editor artifact")
            data = path.read_bytes()
            if name not in VERBATIM and len(data) > 1024 * 1024:
                raise ValueError("unexpected file over 1 MiB")
            check_text(name, data.decode())
            if name in changed:
                before = git("show", f"{base}:{name}") if name in original else b""
                check_exceptions(before, data)
        except (ValueError, OSError) as error:
            yield f"{name}: {error}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    args = parser.parse_args()
    base = git("rev-parse", "--verify", "--end-of-options", args.base + "^{commit}").decode().strip()
    metadata = subprocess.check_output(["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"])
    edges = architecture(json.loads(metadata)["packages"])
    print(f"Checked {len(edges)} crate edges and tracked files against {base}")
    lines = ["### Cargo coupling", "Crate | In | Out | Instability", "---|---:|---:|---:"]
    for name in sorted(LAYERS):
        incoming = sum(target == name for _, target in edges)
        outgoing = sum(source == name for source, _ in edges)
        total = incoming + outgoing
        score = f"{outgoing / total:.2f}" if total else "isolated"
        lines.append(f"{name} | {incoming} | {outgoing} | {score}")
    print(*lines, sep="\n")
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print(*lines, sep="\n", file=summary)
    errors = list(check_files(base))
    if errors:
        raise SystemExit("\n".join(errors))


if __name__ == "__main__":
    main()
