"""Enforce absolute structural limits across the committed Rust source tree."""
import argparse
import collections
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
import tree_sitter_rust
from tree_sitter import Language, Parser

PARSER = Parser(Language(tree_sitter_rust.language()))
LIMITS = json.loads(Path(__file__).with_name("policy.json").read_text())["max"]
BRANCHES = {"if_expression", "while_expression", "for_expression", "loop_expression", "match_expression"}


def walk(node, depth=0):
    yield node, depth
    for child in node.children:
        if child.type not in ("line_comment", "block_comment"):
            yield from walk(child, depth + (node.type in BRANCHES))


def function(node):
    params = node.child_by_field_name("parameters")
    body = node.child_by_field_name("body")
    scores = dict(cyclomatic=1, cognitive=0, nesting=0,
                  arguments=sum(p.type in ("parameter", "self_parameter") for p in params.named_children))
    lines = set()
    for item, depth in walk(body):
        kind = item.type
        if kind in BRANCHES:
            scores["nesting"] = max(scores["nesting"], depth + 1)
            scores["cognitive"] += 1 + depth
        if kind in (BRANCHES - {"match_expression", "loop_expression"}) | {"match_arm", "try_expression", "&&", "||"}:
            scores["cyclomatic"] += 1
        if kind in ("&&", "||", "else"):
            scores["cognitive"] += 1
        if not item.child_count and kind not in ("{", "}", ";", ","):
            lines.add(item.start_point.row)
    return dict(scores, lines=len(lines))


def advisory(node, name, notices):
    if node.type == "function_item":
        params = node.child_by_field_name("parameters")
        types = (p.child_by_field_name("type") for p in params.named_children)
        notices["bool parameters", name] = sum(t is not None and t.text == b"bool" for t in types)
        notices["explicit returns", name] = sum(n.type == "return_expression" for n, _ in walk(node))
    if node.type == "impl_item":
        target = node.child_by_field_name("type").text.decode()
        body = node.child_by_field_name("body")
        for method in body.named_children:
            if method.type == "function_item" and any(
                c.type == "visibility_modifier" and c.text == b"pub" for c in method.children
            ):
                notices["public methods", f"{name}::{target}"] += 1


def analyze(sources, diagnostics=None):
    functions, seen, duplicated, code, comments = {}, {}, set(), set(), set()
    vocabulary = collections.Counter()
    notices = collections.Counter()
    for path, source in sources:
        root = PARSER.parse(source).root_node
        if root.has_error:
            # Rust grammar 0.24 confuses a borrowed identifier with &raw const/mut.
            root = PARSER.parse(re.sub(rb"&raw\b(?!\s+(?:const|mut)\b)", b"&r_w", source)).root_node
        if root.has_error:
            raise ValueError(f"Cannot parse {path}")
        words = collections.deque(maxlen=70)
        rows = collections.deque(maxlen=70)
        unsafe = 0
        complexity = 0
        file_rows = set()
        for item in descendants(root):
            row = item.start_point.row
            if item.type in ("line_comment", "block_comment"):
                comments.update((path, i) for i in range(row, item.end_point.row + 1))
                continue
            if item.type == "function_item":
                key = path + "::" + qualified(item)
                while key in functions:
                    key += "#"
                functions[key] = function(item)
                complexity += functions[key]["cyclomatic"]
                advisory(item, key, notices)
            if item.type == "impl_item":
                advisory(item, path, notices)
            if item.type in ("struct_item", "enum_item", "trait_item", "union_item"):
                name = item.child_by_field_name("name").text.decode()
                notices["type lines", f"{path}::{name}"] = len({
                    n.start_point.row for n, _ in walk(item) if not n.child_count
                })
            if item.child_count:
                continue
            word = item.text
            unsafe += item.type == "unsafe"
            code.add((path, row))
            file_rows.add(row)
            vocabulary[word] += 1
            words.append(word)
            rows.append(row)
            if len(words) == words.maxlen:
                fingerprint = tuple(words)
                if fingerprint in seen:
                    duplicated.update((path, i) for i in rows)
                    other, earlier = seen[fingerprint]
                    duplicated.update((other, i) for i in earlier)
                else:
                    seen[fingerprint] = path, tuple(rows)
        functions[path] = {"unsafe": unsafe}
        notices["file lines", path] = len(file_rows)
        if diagnostics is not None:
            diagnostics[path] = complexity
    if not code or not any("cyclomatic" in metrics for metrics in functions.values()):
        raise ValueError("Missing Rust measurements")
    volume = vocabulary.total() * math.log2(len(vocabulary))
    complexity = sum(m.get("cyclomatic", 0) for m in functions.values())
    count = sum("cyclomatic" in m for m in functions.values())
    mi = 171 - 5.2 * math.log(volume / count) - .23 * complexity / count - 16.2 * math.log(len(code) / count)
    summary = dict(loc=len(code), functions=count, comment_lines=len(comments),
                   duplication=100 * len(duplicated) / len(code), lexical_volume=round(volume),
                   maintainability=round(max(0, min(100, mi * 100 / 171)), 2))
    functions["workspace"] = {"duplication": summary["duplication"]}
    targets = {"file lines": 500, "type lines": 300, "explicit returns": 5,
               "bool parameters": 1, "public methods": 20}
    summary["advisory"] = {
        metric: sorted(((value, name) for (kind, name), value in notices.items()
                        if kind == metric and value > limit), reverse=True)
        for metric, limit in targets.items()
    }
    return functions, summary


def descendants(node):
    yield node
    for child in node.children:
        yield from descendants(child)


def qualified(node):
    parts = []
    while node:
        if node.type == "impl_item":
            parts.append(node.text.split(b"{", 1)[0].decode().strip())
        elif node.type in ("function_item", "mod_item", "trait_item"):
            parts.append(node.child_by_field_name("name").text.decode())
        node = node.parent
    return "::".join(reversed(parts))


def violations(measurements):
    for name, metrics in measurements.items():
        for key, value in metrics.items():
            ceiling = LIMITS[key]
            if value > ceiling:
                yield f"{name}: {key} {value} > {ceiling}"


def sources(ref):
    command = ["ls-tree", "-rz", "--name-only", ref] if ref else ["ls-files", "-z"]
    paths = subprocess.check_output(["git", *command, "src", "crates"]).decode()
    for path in paths.split("\0"):
        if path.endswith(".rs") and (path.startswith("src/") or path.split("/")[2:3] == ["src"]):
            yield path, subprocess.check_output(["git", "show", f"{ref}:{path}"]) if ref else Path(path).read_bytes()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--working-tree", action="store_true", help="read tracked files including local edits")
    parser.add_argument("--complexity", type=Path, help="write per-file complexity for history.mjs")
    args = parser.parse_args()
    complexity = {}
    measurements, current = analyze(sources(None if args.working_tree else "HEAD"), complexity)
    if args.complexity:
        args.complexity.write_text(json.dumps(complexity))
    failures = list(violations(measurements))
    advisory_results = current.pop("advisory")
    output = f"Candidate: {current}\nViolations: {len(failures)}\n" + "\n".join(failures)
    for metric, entries in advisory_results.items():
        output += f"\nAdvisory: {metric} ({len(entries)} above target)"
        for value, name in entries[:5]:
            output += f"\n  {value} {name}"
    print(output)
    if "GITHUB_STEP_SUMMARY" in os.environ:
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            print("```", output, "```", sep="\n", file=summary)
    sys.exit(bool(failures))
