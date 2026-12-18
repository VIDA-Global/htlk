//! SemVer precedence deliberately ignores build metadata.
use super::support::*;
use semver::{Version, VersionReq};
library!("htlk.version","version.rs",
    is_valid(string) -> boolean = |a,_,m| boolean(Version::parse(text(a,0,m)?).is_ok());
    equals(string,string) -> boolean = |a,_,m| boolean(order(a,m)?.is_eq());
    greater_than(string,string) -> boolean = |a,_,m| boolean(order(a,m)?.is_gt());
    less_than(string,string) -> boolean = |a,_,m| boolean(order(a,m)?.is_lt());
    at_least(string,string) -> boolean = |a,_,m| boolean(!order(a,m)?.is_lt());
    at_most(string,string) -> boolean = |a,_,m| boolean(!order(a,m)?.is_gt());
    compare(string,string) -> integer = |a,_,m| number(order(a,m)? as i64);
    between(string,string,string) -> boolean = |a,_,m| {
        let x=parse(a,0,m)?;
        boolean(!x.cmp_precedence(&parse(a,1,m)?).is_lt()&&!x.cmp_precedence(&parse(a,2,m)?).is_gt())
    };
    satisfies(string,string) -> boolean = |a,_,m| boolean(VersionReq::parse(text(a,1,m)?).map_err(|_|E::OperandType)?.matches(&parse(a,0,m)?));
    is_prerelease(string) -> boolean = |a,_,m| boolean(!parse(a,0,m)?.pre.is_empty());
    is_stable(string) -> boolean = |a,_,m| boolean(parse(a,0,m)?.pre.is_empty());
    major(string) -> integer = |a,_,m| component(parse(a,0,m)?.major);
    minor(string) -> integer = |a,_,m| component(parse(a,0,m)?.minor);
    patch(string) -> integer = |a,_,m| component(parse(a,0,m)?.patch);
    prerelease(string) -> opt_string = |a,_,m| part(parse(a,0,m)?.pre.as_str());
    build(string) -> opt_string = |a,_,m| part(parse(a,0,m)?.build.as_str());
);

fn parse(a: &[Arg], i: usize, m: &mut Meter<'_>) -> Result<Version, E> {
    Version::parse(text(a, i, m)?).map_err(|_| E::OperandType)
}

fn order(a: &[Arg], m: &mut Meter<'_>) -> Result<std::cmp::Ordering, E> {
    Ok(parse(a, 0, m)?.cmp_precedence(&parse(a, 1, m)?))
}

fn component(n: u64) -> Output {
    number(n.try_into().map_err(|_| E::OperandType)?)
}

fn part(s: &str) -> Output {
    optional_text((!s.is_empty()).then_some(s))
}
