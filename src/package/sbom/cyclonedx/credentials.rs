//! Removes user names and passwords from the URLs in any text, also from encoded ones.

/// A character of a text, and how many times it is percent-encoded: `@` is 0 times, `%40` once and `%2540` twice.
#[derive(Clone, Copy)]
struct Character {
    start: usize,
    byte: u8,
    encoded: usize,
}

impl Character {
    /// Whether it is one of `bytes`, encoded at most `level` times.
    fn is(self, bytes: &[u8], level: usize) -> bool {
        self.encoded <= level && bytes.contains(&self.byte)
    }

    /// Whether it ends every URL. A URL has such characters only in encoded form.
    fn is_space(self) -> bool {
        self.encoded == 0 && self.byte.is_ascii_whitespace()
    }
}

/// Returns `text` without user names and passwords, or `None` when a password cannot be told from what follows it.
pub(super) fn removed(text: &str) -> Option<String> {
    let characters = characters(text);
    let ats_ahead = ats_ahead(&characters);
    let position = |index: usize| characters.get(index).map_or(text.len(), |it| it.start);
    let mut clean = String::new();
    let mut copied = 0;
    let mut package = false;
    let mut next = 0;
    for index in 0..characters.len() {
        // A password can have an encoded `://`.
        if index < next {
            continue;
        }
        if characters[index].is_space() {
            package = false;
        }
        package |= text.as_bytes()[position(index)..].starts_with(b"pkg:");
        let Some(separator) = characters[index..]
            .get(..3)
            .filter(|it| it.iter().map(|it| it.byte).eq(*b"://"))
        else {
            continue;
        };
        let level = separator.iter().map(|it| it.encoded).max().unwrap_or(0);
        let mut start = index + 3;
        clean.push_str(&text[copied..position(start)]);
        loop {
            let has_at = ats_ahead.get(start).is_some_and(|it| *it);
            match user_length(&characters[start..], has_at, level, package) {
                Some(0) => break,
                Some(length) => start += length,
                None if has_path_after_colon(&characters, index, start) => break,
                None => return None,
            }
        }
        copied = position(start);
        next = start;
    }
    Some(clean + &text[copied..])
}

/// Whether what follows the `://` at `separator` has a path after its colon, and not a password.
///
/// That is so in `git+ssh://git@github.com:org/repo`, where the rest starts after the `@`, and in `file://C:/path`.
fn has_path_after_colon(characters: &[Character], separator: usize, rest: usize) -> bool {
    let is =
        |part: &[Character], text: &[u8]| part.iter().map(|it| it.byte).eq(text.iter().copied());
    let has_scheme = |scheme: &[u8]| {
        let start = separator.checked_sub(scheme.len());
        start.is_some_and(|start| is(&characters[start..separator], scheme))
    };
    let user = &characters[separator + 3..rest];
    let is_drive = characters.get(rest + 1).is_some_and(|it| it.byte == b':');
    (has_scheme(b"ssh") && is(user, b"git@"))
        || (has_scheme(b"file") && user.is_empty() && is_drive)
}

/// For each character, whether an `@` is at it or after it, before the next space.
fn ats_ahead(characters: &[Character]) -> Vec<bool> {
    let mut found = false;
    let mut ats: Vec<_> = characters
        .iter()
        .rev()
        .map(|it| {
            found = !it.is_space() && (found || it.byte == b'@');
            found
        })
        .collect();
    ats.reverse();
    ats
}

fn characters(text: &str) -> Vec<Character> {
    let bytes = text.as_bytes();
    let hex = |start: usize| {
        let digits = text.get(start..start + 2)?;
        // `from_str_radix` accepts a sign.
        digits
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
            .then(|| u8::from_str_radix(digits, 16).ok())?
    };
    let mut characters = Vec::new();
    let mut start = 0;
    while start < bytes.len() {
        let mut character = Character {
            start,
            byte: bytes[start],
            encoded: 0,
        };
        let mut end = start + 1;
        while character.byte == b'%'
            && let Some(byte) = hex(end)
        {
            character.byte = byte;
            character.encoded += 1;
            end += 2;
        }
        characters.push(character);
        start = end;
    }
    characters
}

/// The length of the user name and password, with the `@`, at the start of what follows `://`. It is 0 without them.
///
/// `has_at` says whether `url` has an `@` before the next space, `level` how many times the `://` is encoded, and `package` whether it is in a package URL.
/// `None` means that they can be there, and that nothing tells where they end.
fn user_length(url: &[Character], has_at: bool, level: usize, package: bool) -> Option<usize> {
    let last_at = |end: usize, level| url[..end].iter().rposition(|it| it.is(b"@", level));
    // A URL inside another one is a parameter, which ends before the next one.
    let parameter = package || level > 0;
    // Tools leave `://` as it is in a package URL where they encode the rest, and an encoded `@` cannot be in a host.
    let end = authority_length(url, level.max(1), parameter);
    let host = is_host(url, end);
    if level == 0
        && let Some(at) = last_at(authority_length(url, 0, parameter), 0)
    {
        // In a package URL, the encoded character before this `@` ends the host if the URL is encoded.
        let unclear = package && end < at && (host || last_at(end, 1).is_some());
        return (!unclear).then_some(at + 1);
    }
    if let Some(at) = last_at(end, level.max(1)) {
        return Some(at + 1);
    }
    (host || !has_at).then_some(0)
}

/// The length of the user name, password, host and port.
fn authority_length(url: &[Character], level: usize, parameter: bool) -> usize {
    let end = (0..url.len())
        .find(|&index| {
            url[index].is_space()
                || url[index].is(b"/?#", level)
                || (parameter && starts_parameter(&url[index..]))
        })
        .unwrap_or(url.len());
    // A quote ends a URL in a text. Without an `@` or a possible host before it, it is in a password.
    url[..end]
        .iter()
        .position(|it| it.is(b"\"<>", 0))
        .filter(|&quote| url[..quote].iter().any(|it| it.byte == b'@') || is_host(url, quote))
        .unwrap_or(end)
}

/// Whether `text` starts with the next parameter, such as `&vcs_url=`. A password can have the `&` alone.
fn starts_parameter(text: &[Character]) -> bool {
    let is_name = |it: &&Character| {
        it.encoded == 0 && (it.byte.is_ascii_alphanumeric() || b".-_".contains(&it.byte))
    };
    if !text[0].is(b"&", 0) {
        return false;
    }
    let length = text[1..].iter().take_while(is_name).count();
    length > 0 && text.get(1 + length).is_some_and(|it| it.is(b"=", 0))
}

/// Whether the first `end` characters of `url` can be a host with an optional port, and not a user name and password.
fn is_host(url: &[Character], end: usize) -> bool {
    let bytes: Vec<u8> = url[..end].iter().map(|it| it.byte).collect();
    // An IPv6 address has colons between brackets.
    let address = if bytes.starts_with(b"[") {
        bytes.iter().position(|byte| *byte == b']')
    } else {
        Some(0)
    };
    let Some(address) = address else {
        return false;
    };
    let Some(colon) = bytes[address..].iter().position(|byte| *byte == b':') else {
        return true;
    };
    let port = String::from_utf8_lossy(&bytes[address + colon + 1..]);
    if port.is_empty() {
        // The scheme of another URL, as in `https://https://host`.
        return url[end..]
            .get(..2)
            .is_some_and(|it| it.iter().all(|it| it.byte == b'/'));
    }
    port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok()
}
