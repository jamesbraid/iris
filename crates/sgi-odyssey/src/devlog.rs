//! The names the mounted files use from iris's `devlog`.

#[derive(Clone, Copy, Debug)]
pub enum LogModule {
    Odyssey,
}

#[macro_export]
macro_rules! dlog {
    ($mod:expr, $($arg:tt)*) => {{
        let _ = $mod;
        log::debug!($($arg)*);
    }};
}

/// A guest's own error (a header or mode the board cannot have): `warn`, so a shell can log it
/// as one.
#[macro_export]
macro_rules! dlog_guest {
    ($mod:expr, $($arg:tt)*) => {{
        let _ = $mod;
        log::warn!($($arg)*);
    }};
}

#[macro_export]
macro_rules! dlog_dev {
    ($mod:expr, $($arg:tt)*) => {{
        let _ = $mod;
    }};
}

/// The trace classes a glob pattern names (`select` of iris's `devlog`): comma-separated globs over `names`,
/// `all` for the set `all`, a leading `-` to remove.
pub fn select(pattern: &str, names: &[(&str, u32)], all: u32) -> Result<u32, String> {
    fn glob(p: &str, s: &str) -> bool {
        match p.split_once('*') {
            None => p == s,
            Some((head, rest)) => s.strip_prefix(head)
                .is_some_and(|s| (0..=s.len()).any(|i| s.is_char_boundary(i) && glob(rest, &s[i..]))),
        }
    }
    let mut mask = 0;
    for term in pattern.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let (neg, body) = term.strip_prefix('-').map_or((false, term), |t| (true, t));
        let bits = if body == "all" { all } else { names.iter().filter(|(n, _)| glob(body, n)).fold(0, |b, (_, x)| b | x) };
        if bits == 0 {
            return Err(format!("'{term}' matches nothing (have: all, {})", names.iter().map(|n| n.0).collect::<Vec<_>>().join(", ")));
        }
        if neg { mask &= !bits } else { mask |= bits }
    }
    Ok(mask)
}
