use super::support::*;
library!("htlk.logic","logic.rs",
    xor(boolean,boolean) -> boolean = |a,_,_| boolean(truth(a,0)? ^ truth(a,1)?);
    equivalent(boolean,boolean) -> boolean = |a,_,_| boolean(truth(a,0)? == truth(a,1)?);
    nand(boolean,boolean) -> boolean = |a,_,_| boolean(!(truth(a,0)? && truth(a,1)?));
    nor(boolean,boolean) -> boolean = |a,_,_| boolean(!(truth(a,0)? || truth(a,1)?));
    implies(boolean,boolean) -> boolean = |a,_,_| boolean(!truth(a,0)? || truth(a,1)?);
    all(list_boolean) -> boolean = |a,_,m| boolean(count(a,m,false)?==0);
    none(list_boolean) -> boolean = |a,_,m| boolean(count(a,m,true)?==0);
    any(list_boolean) -> boolean = |a,_,m| boolean(count(a,m,true)?>0);
    exactly_one(list_boolean) -> boolean = |a,_,m| boolean(count(a,m,true)?==1);
    exactly(list_boolean,integer) -> boolean = |a,_,m| boolean(count(a,m,true)?==index(a,1)?);
    at_least(list_boolean,integer) -> boolean = |a,_,m| boolean(count(a,m,true)?>=index(a,1)?);
    at_most(list_boolean,integer) -> boolean = |a,_,m| boolean(count(a,m,true)?<=index(a,1)?);
    majority(list_boolean) -> boolean = |a,_,m| boolean(count(a,m,true)?>array(a,0,m)?.len()/2);
    count_true(list_boolean) -> integer = |a,_,m| number(count(a,m,true)? as i64);
    count_false(list_boolean) -> integer = |a,_,m| number(count(a,m,false)? as i64);
);

fn count(a: &[Arg], m: &mut Meter<'_>, target: bool) -> Result<usize, E> {
    Ok(array(a, 0, m)?
        .iter()
        .filter(|&x| *x == Value::Bool(target))
        .count())
}
