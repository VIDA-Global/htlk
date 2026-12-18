use super::support::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
library!("htlk.net","net.rs",
    is_ip(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<IpAddr>().is_ok());
    is_ipv4(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<Ipv4Addr>().is_ok());
    is_ipv6(string) -> boolean = |a,_,m| boolean(text(a,0,m)?.parse::<Ipv6Addr>().is_ok());
    is_cidr(string) -> boolean = |a,_,m| boolean(network(text(a,0,m)?).is_some());
    in_cidr(string,string) -> boolean = |a,_,m| {
        let (net,n)=network(text(a,1,m)?).ok_or(E::OperandType)?;
        boolean(match (ip(a,m)?,net){
            (IpAddr::V4(x),IpAddr::V4(y))=>(u32::from(x)^u32::from(y)).leading_zeros()>=n,
            (IpAddr::V6(x),IpAddr::V6(y))=>(u128::from(x)^u128::from(y)).leading_zeros()>=n,
            _=>false,
        })
    };
    is_private(string) -> boolean = |a,_,m| boolean(match ip(a,m)?{IpAddr::V4(x)=>x.is_private(),IpAddr::V6(x)=>x.is_unique_local()});
    is_link_local(string) -> boolean = |a,_,m| boolean(match ip(a,m)?{IpAddr::V4(x)=>x.is_link_local(),IpAddr::V6(x)=>x.is_unicast_link_local()});
    is_loopback(string) -> boolean = |a,_,m| boolean(ip(a,m)?.is_loopback());
    is_multicast(string) -> boolean = |a,_,m| boolean(ip(a,m)?.is_multicast());
    is_unspecified(string) -> boolean = |a,_,m| boolean(ip(a,m)?.is_unspecified());
    normalize_ip(string) -> string = |a,_,m| string(ip(a,m)?.to_string());
    is_port(integer) -> boolean = |a,_,_| boolean((1..=65535).contains(&integer(a,0)?));
    is_hostname(string) -> boolean = |a,_,m| boolean(host(text(a,0,m)?));
    is_domain(string) -> boolean = |a,_,m| {let s=text(a,0,m)?;boolean(host(s)&&s.trim_end_matches('.').contains('.')&&s.parse::<IpAddr>().is_err())};
    is_subdomain(string,string) -> boolean = |a,_,m| {
        let x=text(a,0,m)?;
        let base=text(a,1,m)?;
        boolean(host(x)&&host(base)&&x.trim_end_matches('.').to_ascii_lowercase().ends_with(&format!(".{}",base.trim_end_matches('.').to_ascii_lowercase())))
    };
);

fn ip(a: &[Arg], m: &mut Meter<'_>) -> Result<IpAddr, E> {
    text(a, 0, m)?.parse().map_err(|_| E::OperandType)
}

fn network(s: &str) -> Option<(IpAddr, u32)> {
    let (addr, n) = s.split_once('/')?;
    let ip: IpAddr = addr.parse().ok()?;
    let bits = n.parse().ok()?;
    (n.bytes().all(|b| b.is_ascii_digit())
        && bits
            <= if ip.is_ipv4() {
                32
            } else {
                128
            })
    .then_some((ip, bits))
}

fn host(s: &str) -> bool {
    let s = s.strip_suffix('.').unwrap_or(s);
    s.len() <= 253
        && s.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
