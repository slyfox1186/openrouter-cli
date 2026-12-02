//! Which proxy the environment asks for. The HTTP library's own reading of these variables
//! is not used: it goes direct when a value is unusable, which would send a request around
//! the proxy a user relies on.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// What the environment asks for one destination.
#[derive(Debug, PartialEq, Eq)]
pub enum ProxyChoice {
    Direct,
    /// The proxy text and the variable it came from. The text can hold a password, so only
    /// the variable name is ever shown.
    Use {
        variable: &'static str,
        value: String,
    },
}

/// The variables that apply to a URL scheme, most specific first. Plain HTTP reads only the
/// lowercase name: the uppercase one is not trusted, because a web server sets it from a
/// request header for the programs it starts.
fn variables(scheme: &str) -> &'static [&'static str] {
    match scheme {
        "https" => &["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"],
        _ => &["http_proxy", "all_proxy", "ALL_PROXY"],
    }
}

const BLANKS: [char; 2] = [' ', '\t'];

/// The entries of a no-proxy list. Commas separate them; a blank between two entries ends
/// the list, so what follows it is not read.
fn entries(list: &str) -> impl Iterator<Item = &str> {
    let mut ended = false;
    list.split(',').map_while(move |part| {
        if ended {
            return None;
        }
        let part = part.trim_matches(BLANKS);
        let (entry, rest) = part.split_once(BLANKS).unwrap_or((part, ""));
        ended = !rest.is_empty();
        Some(entry)
    })
}

/// The count of leading bits after a slash: digits only, and no more than `width`. A count
/// of 0 means the whole address, as a missing count does.
fn leading_bits(text: &str, width: u32) -> Option<u32> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let bits = text
        .parse::<u32>()
        .ok()
        .filter(|&bits| digits && bits <= width)?;
    Some(if bits == 0 { width } else { bits })
}

/// True when the address is the one `entry` names, or lies in the range it names with a
/// slash and a count of leading bits. An entry that is not an address of the same kind, or
/// whose count is not usable, names nothing.
fn in_range(address: IpAddr, entry: &str) -> bool {
    let (network, count) = entry.split_once('/').unwrap_or((entry, "0"));
    let same_start = |differing: u128, width: u32| {
        leading_bits(count, width).is_some_and(|bits| differing >> (width - bits) == 0)
    };
    match address {
        IpAddr::V4(address) => network.parse::<Ipv4Addr>().is_ok_and(|network| {
            same_start(
                u128::from(u32::from(address) ^ u32::from(network)),
                u32::BITS,
            )
        }),
        IpAddr::V6(address) => network
            .parse::<Ipv6Addr>()
            .is_ok_and(|network| same_start(u128::from(address) ^ u128::from(network), u128::BITS)),
    }
}

/// True when `entry` is the host name or a parent domain of it, whatever the letter case. One
/// dot at either end of the entry is ignored.
fn names(entry: &str, host: &str) -> bool {
    let entry = entry.strip_suffix('.').unwrap_or(entry);
    let entry = entry.strip_prefix('.').unwrap_or(entry);
    let Some(split) = host.len().checked_sub(entry.len()) else {
        return false;
    };
    !entry.is_empty()
        && host.is_char_boundary(split)
        && host[split..].eq_ignore_ascii_case(entry)
        && (split == 0 || host[..split].ends_with('.'))
}

/// True when the no-proxy list names `host`, read the way version 0.1.14's HTTP library read
/// it, so a list written for that version sends the same requests around the proxy. A lone
/// `*` names every host. A host name is matched by itself and by its parent domains; an
/// address by the same address or a range holding it, written without brackets.
fn bypassed(list: &str, host: &str) -> bool {
    if list == "*" {
        return true;
    }
    let bracketed = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'));
    let address = match bracketed {
        Some(inner) => inner.parse::<Ipv6Addr>().ok().map(IpAddr::V6),
        None => host.parse::<Ipv4Addr>().ok().map(IpAddr::V4),
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    entries(list).any(|entry| match address {
        Some(address) => in_range(address, entry),
        None => bracketed.is_none() && names(entry, host),
    })
}

/// The proxy for a request to `host` over `scheme`. `lookup` reads one environment variable;
/// an empty value counts as unset.
pub fn proxy_choice(
    scheme: &str,
    host: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> ProxyChoice {
    let set = |name: &str| lookup(name).filter(|value| !value.is_empty());
    let Some((variable, value)) = variables(scheme)
        .iter()
        .find_map(|&name| set(name).map(|value| (name, value)))
    else {
        return ProxyChoice::Direct;
    };
    match set("no_proxy").or_else(|| set("NO_PROXY")) {
        Some(list) if bypassed(&list, host) => ProxyChoice::Direct,
        _ => ProxyChoice::Use { variable, value },
    }
}

#[cfg(test)]
mod tests;
