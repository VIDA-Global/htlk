//! Apply after rustfmt, which already limits consecutive blank lines.
use proc_macro2::Span;
use std::error::Error;
use std::process::Command;
use std::{env, fs};
use syn::spanned::Spanned;
use syn::{ImplItem, Item, TraitItem};

fn boundaries<T: Spanned>(
    items: &[T],
    separate: impl Fn(&T) -> bool,
    gaps: &mut Vec<(Span, Span)>,
) {
    for pair in items.windows(2) {
        if separate(&pair[0]) || separate(&pair[1]) {
            gaps.push((pair[0].span(), pair[1].span()));
        }
    }
}

fn collect(items: &[Item], gaps: &mut Vec<(Span, Span)>) {
    boundaries(
        items,
        |item| {
            matches!(
                item,
                Item::Fn(_)
                    | Item::Struct(_)
                    | Item::Enum(_)
                    | Item::Trait(_)
                    | Item::Impl(_)
                    | Item::Union(_)
            )
        },
        gaps,
    );
    for item in items {
        match item {
            Item::Mod(module) => {
                if let Some((_, inner)) = &module.content {
                    collect(inner, gaps);
                }
            },
            Item::Impl(block) => boundaries(&block.items, |i| matches!(i, ImplItem::Fn(_)), gaps),
            Item::Trait(block) => boundaries(&block.items, |i| matches!(i, TraitItem::Fn(_)), gaps),
            _ => {},
        }
    }
}

fn missing(source: &str) -> syn::Result<Vec<usize>> {
    let mut gaps = Vec::new();
    collect(&syn::parse_file(source)?.items, &mut gaps);
    let lines: Vec<_> = source.lines().collect();
    // Insert after the previous item, before leading comments and attributes.
    let mut positions: Vec<_> = gaps
        .into_iter()
        .filter_map(|(previous, next)| {
            let end = previous.end().line;
            let start = next.start().line;
            (end < start
                && !lines[end..start - 1]
                    .iter()
                    .any(|line| line.trim().is_empty()))
            .then_some(end)
        })
        .collect();
    positions.sort_unstable();
    Ok(positions)
}

fn apply(source: &str, positions: &[usize]) -> String {
    let mut result = String::new();
    let mut pending = positions.iter().copied().peekable();
    for (i, line) in source.split_inclusive('\n').enumerate() {
        if pending.next_if_eq(&i).is_some() {
            result.push('\n');
        }
        result.push_str(line);
    }
    result
}

fn main() -> Result<(), Box<dyn Error>> {
    let write = match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "--write" => true,
        _ => return Err("usage: item-spacing [--write]".into()),
    };
    let files = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "*.rs",
        ])
        .output()?;
    if !files.status.success() {
        return Err("git ls-files failed".into());
    }
    let mut failed = false;
    for path in std::str::from_utf8(&files.stdout)?.split_terminator('\0') {
        let source = fs::read_to_string(path)?;
        let positions = missing(&source).map_err(|e| format!("{path}: {e}"))?;
        if positions.is_empty() {
            continue;
        }
        if write {
            fs::write(path, apply(&source, &positions))?;
        } else {
            failed = true;
            for line in positions {
                eprintln!("{path}:{line}: expected a blank line after this item");
            }
        }
    }
    if failed {
        return Err(
            "run cargo run --locked --manifest-path tools/item-spacing/Cargo.toml -- --write"
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_definitions_without_splitting_docs_or_compact_groups() {
        let expected = r#"mod inner {
    use a::A;
    use b::B;
    const X: u8 = 1;
    const Y: u8 = 2;

    struct S;

    impl S {
        fn a() {}

        // Details
        /// Docs
        #[inline]
        fn b() {}
    }

    trait T {
        fn a();

        fn b();
    }
}
"#;
        let input = expected.replace("\n\n", "\n");
        assert_eq!(apply(&input, &missing(&input).unwrap()), expected);
        assert!(missing(expected).unwrap().is_empty());
    }

    #[test]
    fn preserves_literal_and_macro_contents() {
        let source =
            "fn f() { let s = \"\nfn a() {}\nfn b() {}\n\"; }\n\nm! {\nfn a() {}\nfn b() {}\n}\n";
        assert!(missing(source).unwrap().is_empty());
    }
}
