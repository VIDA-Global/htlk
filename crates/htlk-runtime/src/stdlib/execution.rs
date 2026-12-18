//! All outcomes are supplied, settled values; no scheduler access.
use super::support::*;
library!("htlk.execution","execution.rs",
    succeeded(status) -> boolean = |a,_,m| boolean(text(a,0,m)?=="succeeded");
    failed(status) -> boolean = |a,_,m| boolean(text(a,0,m)?=="failed");
    skipped(status) -> boolean = |a,_,m| boolean(text(a,0,m)?=="skipped");
    cancelled(status) -> boolean = |a,_,m| boolean(text(a,0,m)?=="cancelled");
    all_succeeded(list_status) -> boolean = |a,_,m| boolean(count(a,m,"succeeded")?==array(a,0,m)?.len());
    any_succeeded(list_status) -> boolean = |a,_,m| boolean(count(a,m,"succeeded")?>0);
    all_failed(list_status) -> boolean = |a,_,m| boolean(count(a,m,"failed")?==array(a,0,m)?.len());
    any_failed(list_status) -> boolean = |a,_,m| boolean(count(a,m,"failed")?>0);
    none_failed(list_status) -> boolean = |a,_,m| boolean(count(a,m,"failed")?==0);
    success_count(list_status) -> integer = |a,_,m| number(count(a,m,"succeeded")? as i64);
    failure_count(list_status) -> integer = |a,_,m| number(count(a,m,"failed")? as i64);
    quorum(list_status,integer) -> boolean = |a,_,m| boolean(count(a,m,"succeeded")?>=index(a,1)?);
    success_ratio(list_status) -> opt_float = |a,_,m| {
        let n=array(a,0,m)?.len();
        if n==0{Ok(V::Absent)}else{float(count(a,m,"succeeded")? as f64/n as f64)}
    };
);

fn count(a: &[Arg], m: &mut Meter<'_>, target: &str) -> Result<usize, E> {
    Ok(array(a, 0, m)?
        .iter()
        .filter(|x| matches!(x,Value::Text(s) if s==target))
        .count())
}
