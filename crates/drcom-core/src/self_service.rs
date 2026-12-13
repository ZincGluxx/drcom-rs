//! Campus self-service portal (`info.php`) parser, MAC matcher, and balance estimator.
//!
//! Supports HTML fetched directly from the local WebView login window as well
//! as saved `info.php` files (GB2312/GBK or UTF-8) and plain text copied from
//! a browser. All network/balance data stays local in preferences; no HTTP
//! requests are made here.

use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

/// Parsed fields from the campus self-service portal (`info.php`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelfServiceInfo {
    pub username: Option<String>,
    pub email: Option<String>,
    pub mac: Option<String>,
    pub balance: Option<i32>,
    pub ipv4: Option<String>,
    pub gateway: Option<String>,
    pub mask: Option<String>,
    pub primary_dns: Option<String>,
    pub secondary_dns: Option<String>,
}

impl SelfServiceInfo {
    fn is_empty(&self) -> bool {
        self.username.is_none()
            && self.email.is_none()
            && self.mac.is_none()
            && self.balance.is_none()
            && self.ipv4.is_none()
            && self.gateway.is_none()
            && self.mask.is_none()
            && self.primary_dns.is_none()
            && self.secondary_dns.is_none()
    }
}

/// Persisted balance snapshot recorded when importing `info.php`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalanceRecord {
    pub base_balance: i32,
    pub recorded_year: u16,
    pub recorded_month: u8,
    #[serde(default)]
    pub zero_reminded: bool,
}

/// Normalizes the account text used for ownership comparisons. Account case is
/// intentionally preserved while surrounding whitespace is removed.
pub fn normalize_account(value: &str) -> String {
    value.trim().to_owned()
}

/// Returns whether imported metadata is safe to use for the current account.
/// A missing owner represents legacy data and therefore requires explicit user
/// confirmation before reminders or MAC mismatch warnings are shown.
pub fn metadata_owned_by(owner: Option<&str>, account: &str) -> bool {
    !account.trim().is_empty() && owner.is_some_and(|owner| owner.trim() == account.trim())
}

/// Action recommended by [`evaluate_reminder`] for the current balance state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BalanceReminder {
    None,
    ZeroOnce,
    EveryLoginArrears,
}

/// Decodes raw bytes from a saved `info.php` file or clipboard payload.
///
/// Valid UTF-8 (including pure ASCII) is returned directly; otherwise the bytes
/// are decoded as simplified Chinese (GB2312/GBK).
pub fn decode_bytes(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        text.to_owned()
    } else {
        crate::login_response::decode_simplified_chinese(bytes)
    }
}

/// Parses either raw `info.php` HTML or plain text copied from a browser.
pub fn parse(input: &str) -> Result<SelfServiceInfo, String> {
    let mut info = SelfServiceInfo::default();
    let trimmed = input.trim_start_matches('\u{feff}');

    if contains_html_table(trimmed) {
        for row in extract_html_rows(trimmed) {
            if row.len() >= 2
                && let Some((field, rest)) = strip_known_label_prefix(&row[0])
                && rest.is_empty()
            {
                apply_field(&mut info, field, &row[1]);
            }
        }
    }

    if info.is_empty() {
        parse_plain_text(trimmed, &mut info);
    }

    if info.is_empty() {
        return Err(
            "未识别到自助服务平台用户信息（请粘贴页面内容，或导入保存的 info.php 文件）"
                .to_string(),
        );
    }

    Ok(info)
}

/// Compares a registered MAC from `info.php` against the active adapter's MAC.
///
/// Normalizes both values to 12 uppercase hex characters; returns `true` when
/// either value is empty or `"--"`.
pub fn mac_matches(registered: &str, current: &str) -> bool {
    let reg = registered.trim();
    let cur = current.trim();
    if reg.is_empty() || reg == "--" || cur.is_empty() || cur == "--" {
        return true;
    }
    match (normalize_mac_hex(reg), normalize_mac_hex(cur)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Estimates the current balance in yuan from a recorded [`BalanceRecord`].
///
/// The recorded month is never deducted; each subsequent month up to and
/// including `(current_year, current_month)` deducts `20` yuan, except February
/// (`2`) and July (`7`), which are free.
pub fn estimated_balance(record: &BalanceRecord, current_year: u16, current_month: u8) -> i32 {
    let rec_m = record.recorded_month.clamp(1, 12);
    let cur_m = current_month.clamp(1, 12);
    if (current_year, cur_m) <= (record.recorded_year, rec_m) {
        return record.base_balance;
    }
    // Each full year contains ten billable months. Counting them directly
    // also bounds the cost of an old or corrupt import with an extreme year.
    fn billable(year: u16, month: u8) -> i32 {
        i32::from(year) * 10 + i32::from(month) - i32::from(month >= 2) - i32::from(month >= 7)
    }
    let months = billable(current_year, cur_m) - billable(record.recorded_year, rec_m);
    record.base_balance.saturating_sub(months * 20)
}

/// Evaluates whether a balance reminder should fire for `(current_year, current_month)`.
pub fn evaluate_reminder(
    record: &BalanceRecord,
    current_year: u16,
    current_month: u8,
    on_login: bool,
) -> (i32, BalanceReminder) {
    let est = estimated_balance(record, current_year, current_month);
    let reminder = if est <= -20 {
        if on_login {
            BalanceReminder::EveryLoginArrears
        } else {
            BalanceReminder::None
        }
    } else if est <= 0 {
        if !record.zero_reminded {
            BalanceReminder::ZeroOnce
        } else {
            BalanceReminder::None
        }
    } else {
        BalanceReminder::None
    };
    (est, reminder)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Email,
    Mac,
    Balance,
    Ipv4,
    Gateway,
    Mask,
    PrimaryDns,
    SecondaryDns,
}

fn apply_field(info: &mut SelfServiceInfo, field: Field, raw_value: &str) {
    let cleaned = normalize_spaces(raw_value);
    let val = cleaned.trim();
    if val.is_empty() {
        return;
    }
    match field {
        Field::Email => {
            info.email = Some(val.to_string());
            let username = val.split_once('@').map_or(val, |(left, _)| left.trim());
            if !username.is_empty() {
                info.username = Some(username.to_string());
            }
        }
        Field::Mac => {
            if let Some(hex) = normalize_mac_hex(val) {
                info.mac = Some(format_mac_colon(&hex));
            }
        }
        Field::Balance => {
            if let Some(amount) = parse_leading_i32(val) {
                info.balance = Some(amount);
            }
        }
        Field::Ipv4 => {
            if let Some(ip) = parse_ipv4(val) {
                info.ipv4 = Some(ip);
            }
        }
        Field::Gateway => {
            if let Some(ip) = parse_ipv4(val) {
                info.gateway = Some(ip);
            }
        }
        Field::Mask => {
            if let Some(ip) = parse_ipv4(val) {
                info.mask = Some(ip);
            }
        }
        Field::PrimaryDns => {
            if let Some(ip) = parse_ipv4(val) {
                info.primary_dns = Some(ip);
            }
        }
        Field::SecondaryDns => {
            if let Some(ip) = parse_ipv4(val) {
                info.secondary_dns = Some(ip);
            }
        }
    }
}

fn parse_plain_text(input: &str, info: &mut SelfServiceInfo) {
    let lines: Vec<String> = input
        .lines()
        .map(|line| {
            let decoded = decode_common_entities(line);
            normalize_spaces(&decoded).trim().to_string()
        })
        .filter(|line| !line.is_empty())
        .collect();

    let mut i = 0;
    while i < lines.len() {
        let line = &lines[i];
        if let Some((field, value)) = split_plain_line(line) {
            if !value.is_empty() {
                apply_field(info, field, value);
            } else if let Some(next) = lines.get(i + 1)
                && split_plain_line(next).is_none()
            {
                apply_field(info, field, next);
                i += 1;
            }
        }
        i += 1;
    }
}

fn split_plain_line(line: &str) -> Option<(Field, &str)> {
    if let Some((left, right)) = line.split_once('\t') {
        let (field, rest) = strip_known_label_prefix(left.trim())?;
        if rest.is_empty() {
            return Some((field, right.trim()));
        }
    }
    strip_known_label_prefix(line)
}

fn strip_known_label_prefix(input: &str) -> Option<(Field, &str)> {
    const PATTERNS: &[(Field, &[&str])] = &[
        (Field::Email, &["电子信箱"]),
        (Field::Mac, &["网卡物理地址"]),
        (Field::Balance, &["帐户余额", "账户余额"]),
        (Field::Ipv4, &["ip地址", "ip 地址"]),
        (Field::Gateway, &["网关地址"]),
        (Field::Mask, &["子网掩码"]),
        (Field::PrimaryDns, &["首选dns", "首选 dns"]),
        (Field::SecondaryDns, &["备用dns", "备用 dns"]),
    ];

    let trimmed = input.trim();
    for &(field, aliases) in PATTERNS {
        for &alias in aliases {
            if let Some(rest) = strip_prefix_ascii_case(trimmed, alias) {
                if rest.is_empty() {
                    return Some((field, ""));
                }
                if rest.starts_with([':', '：']) || rest.starts_with(char::is_whitespace) {
                    let value = rest
                        .trim_start_matches(|c: char| c == ':' || c == '：' || c.is_whitespace())
                        .trim();
                    return Some((field, value));
                }
            }
        }
    }
    None
}

fn strip_prefix_ascii_case<'a>(haystack: &'a str, prefix: &str) -> Option<&'a str> {
    if haystack.len() < prefix.len() || !haystack.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = haystack.split_at(prefix.len());
    if head.eq_ignore_ascii_case(prefix) {
        Some(tail)
    } else {
        None
    }
}

fn contains_html_table(input: &str) -> bool {
    let bytes = input.as_bytes();
    let has_tr = find_tag_ascii(bytes, 0, b"tr", false).is_some();
    let has_td = find_tag_ascii(bytes, 0, b"td", false).is_some();
    has_tr && has_td
}

fn extract_html_rows(html: &str) -> Vec<Vec<String>> {
    let cleaned_html = strip_html_comments(html);
    let bytes = cleaned_html.as_bytes();
    let mut rows = Vec::new();
    let mut pos = 0;
    let mut open_tr_content_start: Option<usize> = None;

    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            pos += 1;
            continue;
        }
        if let Some(tag_end) = match_open_tag(bytes, pos, b"tr") {
            open_tr_content_start = Some(tag_end + 1);
            pos = tag_end + 1;
        } else if let Some(tag_end) = match_close_tag(bytes, pos, b"tr") {
            if let Some(content_start) = open_tr_content_start.take()
                && content_start <= pos
            {
                let cells = extract_html_cells(&cleaned_html[content_start..pos]);
                if cells.len() >= 2 {
                    rows.push(cells);
                }
            }
            pos = tag_end + 1;
        } else {
            pos += 1;
        }
    }

    rows
}

fn extract_html_cells(row_html: &str) -> Vec<String> {
    let bytes = row_html.as_bytes();
    let mut cells = Vec::new();
    let mut pos = 0;
    let mut open_td_start: Option<usize> = None;

    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            pos += 1;
            continue;
        }
        if let Some(tag_end) = match_open_tag(bytes, pos, b"td") {
            if let Some(prev_start) = open_td_start.take()
                && prev_start <= pos
            {
                cells.push(clean_html_cell(&row_html[prev_start..pos]));
            }
            open_td_start = Some(tag_end + 1);
            pos = tag_end + 1;
        } else if let Some(tag_end) = match_close_tag(bytes, pos, b"td") {
            if let Some(start) = open_td_start.take()
                && start <= pos
            {
                cells.push(clean_html_cell(&row_html[start..pos]));
            }
            pos = tag_end + 1;
        } else {
            pos += 1;
        }
    }

    if let Some(start) = open_td_start
        && start <= row_html.len()
    {
        cells.push(clean_html_cell(&row_html[start..]));
    }

    cells
}

fn clean_html_cell(cell_html: &str) -> String {
    let mut stripped = String::with_capacity(cell_html.len());
    let mut in_tag = false;
    let mut quote: Option<char> = None;

    for ch in cell_html.chars() {
        if in_tag {
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                }
            } else if ch == '"' || ch == '\'' {
                quote = Some(ch);
            } else if ch == '>' {
                in_tag = false;
            }
        } else if ch == '<' {
            in_tag = true;
            stripped.push(' ');
        } else {
            stripped.push(ch);
        }
    }

    let decoded = decode_common_entities(&stripped);
    normalize_spaces(&decoded)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_html_comments(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn find_tag_ascii(bytes: &[u8], start: usize, name: &[u8], closing: bool) -> Option<usize> {
    let mut pos = start;
    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            let matched = if closing {
                match_close_tag(bytes, pos, name)
            } else {
                match_open_tag(bytes, pos, name)
            };
            if matched.is_some() {
                return Some(pos);
            }
        }
        pos += 1;
    }
    None
}

fn match_open_tag(bytes: &[u8], lt_pos: usize, name: &[u8]) -> Option<usize> {
    let after_lt = lt_pos + 1;
    let after_name = after_lt + name.len();
    if bytes.len() <= after_name || !bytes[after_lt..after_name].eq_ignore_ascii_case(name) {
        return None;
    }
    let next = bytes[after_name];
    if next != b'>' && !next.is_ascii_whitespace() {
        return None;
    }
    find_tag_gt(bytes, after_name)
}

fn match_close_tag(bytes: &[u8], lt_pos: usize, name: &[u8]) -> Option<usize> {
    let after_slash = lt_pos + 2;
    let after_name = after_slash + name.len();
    if bytes.get(lt_pos + 1) != Some(&b'/')
        || bytes.len() <= after_name
        || !bytes[after_slash..after_name].eq_ignore_ascii_case(name)
    {
        return None;
    }
    let next = bytes[after_name];
    if next != b'>' && !next.is_ascii_whitespace() {
        return None;
    }
    find_tag_gt(bytes, after_name)
}

fn find_tag_gt(bytes: &[u8], mut pos: usize) -> Option<usize> {
    let mut quote: Option<u8> = None;
    while pos < bytes.len() {
        let b = bytes[pos];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(pos);
        }
        pos += 1;
    }
    None
}

fn decode_common_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        let replacement = [
            ("&nbsp;", " "),
            ("&NBSP;", " "),
            ("&#160;", " "),
            ("&amp;", "&"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&#39;", "'"),
        ]
        .into_iter()
        .find_map(|(entity, value)| {
            strip_prefix_ascii_case(after, entity).map(|tail| (value, tail))
        });
        if let Some((value, tail)) = replacement {
            out.push_str(value);
            rest = tail;
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

fn normalize_spaces(input: &str) -> String {
    input.replace('\u{3000}', " ")
}

fn normalize_mac_hex(raw: &str) -> Option<String> {
    let hex: String = raw
        .chars()
        .filter(|c| *c != '-' && *c != ':' && !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if hex.len() == 12 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex)
    } else {
        None
    }
}

fn format_mac_colon(hex: &str) -> String {
    debug_assert_eq!(hex.len(), 12);
    let bytes = hex.as_bytes();
    (0..6)
        .map(|i| std::str::from_utf8(&bytes[i * 2..i * 2 + 2]).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(":")
}

fn parse_leading_i32(val: &str) -> Option<i32> {
    let trimmed = val.trim();
    let mut chars = trimmed.char_indices().peekable();
    let mut end = 0;
    let mut has_digit = false;
    if let Some(&(idx, ch)) = chars.peek()
        && (ch == '+' || ch == '-')
    {
        end = idx + ch.len_utf8();
        chars.next();
    }
    for (idx, ch) in chars {
        if ch.is_ascii_digit() {
            has_digit = true;
            end = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    if !has_digit {
        return None;
    }
    trimmed[..end].parse::<i32>().ok()
}

fn parse_ipv4(val: &str) -> Option<String> {
    val.trim().parse::<Ipv4Addr>().ok().map(|ip| ip.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synthetic_gb2312_html_bytes() {
        // Synthetic HTML matching the `info.php` table layout; encoded in GBK/GB2312.
        // `电子信箱`, `网卡物理地址`, `帐户余额`, `详细清单`, `IP地址`, `网关地址`, `子网掩码`, `首选DNS`, `备用DNS`.
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(
            br#"<!DOCTYPE html><html><head><meta http-equiv="Content-Type" content="text/html; charset=gb2312" /></head><body>
<TABLE><TR><TD></TD><TD>
<table border=0 cellspacing=1 width=85%>
<tr bgcolor=#ffffff><td class=p2 height="26">"#,
        );
        // `电子信箱`
        bytes.extend_from_slice(&[0xb5, 0xe7, 0xd7, 0xd3, 0xd0, 0xc5, 0xcf, 0xe4]);
        bytes.extend_from_slice(
            br#"</td><td>testuser@mails.jlu.edu.cn</td></tr>
<tr bgcolor=#FFFFff><td class=p2 height="26"><span id=pmail></span>"#,
        );
        // `详细地址` (non-target field)
        bytes.extend_from_slice(&[0xcf, 0xea, 0xcf, 0xb8, 0xb5, 0xd8, 0xd6, 0xb7]);
        bytes.extend_from_slice(
            br#"</td><td>101</td></tr>
<tr bgcolor=#ffffff><td class=p2  height="26"> "#,
        );
        // `网卡物理地址`
        bytes.extend_from_slice(&[
            0xcd, 0xf8, 0xbf, 0xa8, 0xce, 0xef, 0xc0, 0xed, 0xb5, 0xd8, 0xd6, 0xb7,
        ]);
        bytes.extend_from_slice(
            br#"</td><td class=p1>aabbccddeeff</td></tr>
<tr bgcolor=#ffffff><td class=p2 height="26"> <font color=red>"#,
        );
        // `帐户余额`
        bytes.extend_from_slice(&[0xd5, 0xca, 0xbb, 0xa7, 0xd3, 0xe0, 0xb6, 0xee]);
        bytes.extend_from_slice(br#"</font></td><td><font color=red>160</font>"#);
        // `\u{3000}\u{3000}` in GBK is `0xA1 0xA1 0xA1 0xA1`
        bytes.extend_from_slice(&[0xa1, 0xa1, 0xa1, 0xa1]);
        bytes.extend_from_slice(br#"<a href="?menu=charge_list">"#);
        // `详细清单`
        bytes.extend_from_slice(&[0xcf, 0xea, 0xcf, 0xb8, 0xc7, 0xe5, 0xb5, 0xa5]);
        bytes.extend_from_slice(
            br#"</a></td></tr><tr bgcolor=#ffffff><td class=p2 height="26">  IP"#,
        );
        // `地址`
        bytes.extend_from_slice(&[0xb5, 0xd8, 0xd6, 0xb7]);
        bytes.extend_from_slice(
            br#"</td><td class=p2>10.0.0.9</td></tr>
<tr bgcolor=#ffffff><td class=p2 height="26">  "#,
        );
        // `网关地址`
        bytes.extend_from_slice(&[0xcd, 0xf8, 0xb9, 0xd8, 0xb5, 0xd8, 0xd6, 0xb7]);
        bytes.extend_from_slice(
            br#"</td><td class=p2>10.0.0.1</td></tr>
<tr bgcolor=#ffffff><td class=p2 height="26">  "#,
        );
        // `子网掩码`
        bytes.extend_from_slice(&[0xd7, 0xd3, 0xcd, 0xf8, 0xd1, 0xda, 0xc2, 0xeb]);
        bytes.extend_from_slice(
            br#"</td><td class=p2>255.255.255.0</td></tr>
<tr bgcolor=#ffffff><td class=p2 height="26">"#,
        );
        // `首选DNS`
        bytes.extend_from_slice(&[0xca, 0xd7, 0xd1, 0xa1]);
        bytes.extend_from_slice(
            br#"DNS</td><td class=p2>10.10.10.10</td></tr>
<tr bgcolor=#ffffff><td class=p2 height="26">"#,
        );
        // `备用DNS`
        bytes.extend_from_slice(&[0xb1, 0xb8, 0xd3, 0xc3]);
        bytes.extend_from_slice(br#"DNS</td><td class=p2>202.98.18.3</td></tr></table></TD></TR></TABLE></body></html>"#);

        let decoded = decode_bytes(&bytes);
        let parsed = parse(&decoded).expect("GB2312 HTML parses");
        assert_eq!(parsed.email.as_deref(), Some("testuser@mails.jlu.edu.cn"));
        assert_eq!(parsed.username.as_deref(), Some("testuser"));
        assert_eq!(parsed.mac.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(parsed.balance, Some(160));
        assert_eq!(parsed.ipv4.as_deref(), Some("10.0.0.9"));
        assert_eq!(parsed.gateway.as_deref(), Some("10.0.0.1"));
        assert_eq!(parsed.mask.as_deref(), Some("255.255.255.0"));
        assert_eq!(parsed.primary_dns.as_deref(), Some("10.10.10.10"));
        assert_eq!(parsed.secondary_dns.as_deref(), Some("202.98.18.3"));
    }

    #[test]
    fn parses_utf8_html_with_inner_tags_entities_and_negative_balance() {
        let html = r#"
        <table>
          <tr><td>&nbsp;电子信箱&nbsp;</td><td><span id=pmail></span>plainuser</td></tr>
          <tr><td>网卡物理地址</td><td>aa-bb-cc-dd-ee-ff</td></tr>
          <tr><td><font color=red>账户余额</font></td><td><font color=red>-20.00</font>　<a href="?x=1">详细清单</a></td></tr>
          <tr><td>IP地址</td><td>10.0.0.9</td></tr>
          <tr><td>网关地址</td><td>10.0.0.1</td></tr>
          <tr><td>子网掩码</td><td>255.255.255.0</td></tr>
          <tr><td>首选DNS</td><td>10.10.10.10</td></tr>
          <tr><td>备用DNS</td><td>202.98.18.3</td></tr>
        </table>
        "#;
        let decoded = decode_bytes(html.as_bytes());
        let parsed = parse(&decoded).expect("UTF-8 HTML parses");
        assert_eq!(parsed.email.as_deref(), Some("plainuser"));
        assert_eq!(parsed.username.as_deref(), Some("plainuser"));
        assert_eq!(parsed.mac.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(parsed.balance, Some(-20));
        assert_eq!(parsed.ipv4.as_deref(), Some("10.0.0.9"));
        assert_eq!(parsed.gateway.as_deref(), Some("10.0.0.1"));
        assert_eq!(parsed.mask.as_deref(), Some("255.255.255.0"));
        assert_eq!(parsed.primary_dns.as_deref(), Some("10.10.10.10"));
        assert_eq!(parsed.secondary_dns.as_deref(), Some("202.98.18.3"));
    }

    #[test]
    fn parses_plain_clipboard_text_variants_and_rejects_unrecognized_input() {
        let tabbed = "\u{feff}电子信箱\ttestuser@mails.jlu.edu.cn\n\
                       网卡物理地址\tAA:BB:CC:DD:EE:FF\n\
                       帐户余额\t0\u{3000}\u{3000}详细清单\n\
                       IP地址\t10.0.0.9\n\
                       网关地址\t10.0.0.1\n\
                       子网掩码\t255.255.255.0\n\
                       首选DNS\t10.10.10.10\n\
                       备用DNS\t202.98.18.3\n";
        let info = parse(tabbed).expect("tabbed clipboard text parses");
        assert_eq!(info.username.as_deref(), Some("testuser"));
        assert_eq!(info.balance, Some(0));
        assert_eq!(info.ipv4.as_deref(), Some("10.0.0.9"));

        let spaced_and_multiline = "电子信箱：testuser@mails.jlu.edu.cn\n\
                                    网卡物理地址\n\
                                    aa bb cc dd ee ff\n\
                                    账户余额 40\n\
                                    IP 地址 10.0.0.9\n\
                                    网关地址: 10.0.0.1\n\
                                    子网掩码\n\
                                    255.255.255.0\n\
                                    首选 DNS\t10.10.10.10\n\
                                    备用 DNS 202.98.18.3\n";
        let info2 = parse(spaced_and_multiline).expect("spaced/multiline clipboard text parses");
        assert_eq!(
            info2,
            SelfServiceInfo {
                balance: Some(40),
                ..info
            }
        );

        assert!(parse("   \n无关文本内容\n12345 ").is_err());
        assert!(parse("IP地址\tnot-an-ip").is_err());
    }

    #[test]
    fn mac_matching_normalizes_separators_case_and_empty_placeholders() {
        assert!(mac_matches("AABBCCDDEEFF", "aa:bb:cc:dd:ee:ff"));
        assert!(mac_matches("aa-bb-cc-dd-ee-ff", "AA:BB:CC:DD:EE:FF"));
        assert!(mac_matches("", "AA:BB:CC:DD:EE:FF"));
        assert!(mac_matches("AA:BB:CC:DD:EE:FF", "--"));
        assert!(!mac_matches("AA:BB:CC:DD:EE:FF", "11:22:33:44:55:66"));
        assert!(!mac_matches("AA:BB:CC:DD:EE:FF", "invalid-mac"));
    }

    #[test]
    fn estimated_balance_skips_recorded_month_and_feb_jul_free_months_across_years() {
        let record = BalanceRecord {
            base_balance: 100,
            recorded_year: 2026,
            recorded_month: 1,
            zero_reminded: false,
        };
        // Same or earlier month is never deducted.
        assert_eq!(estimated_balance(&record, 2025, 12), 100);
        assert_eq!(estimated_balance(&record, 2026, 1), 100);
        // Feb is free.
        assert_eq!(estimated_balance(&record, 2026, 2), 100);
        // Mar deducts 20.
        assert_eq!(estimated_balance(&record, 2026, 3), 80);
        // Apr, May, Jun deduct 60; Jul is free -> 20.
        assert_eq!(estimated_balance(&record, 2026, 7), 20);
        // Aug deducts 20 -> 0.
        assert_eq!(estimated_balance(&record, 2026, 8), 0);
        // Sep deducts 20 -> -20.
        assert_eq!(estimated_balance(&record, 2026, 9), -20);

        // Cross-year deduction: Nov 2025 (60) -> Mar 2026 (Dec, Jan, [Feb free], Mar = 3 * 20 = 60 -> 0).
        let cross_year = BalanceRecord {
            base_balance: 60,
            recorded_year: 2025,
            recorded_month: 11,
            zero_reminded: false,
        };
        assert_eq!(estimated_balance(&cross_year, 2026, 3), 0);
        assert_eq!(estimated_balance(&cross_year, 2026, 4), -20);
    }

    #[test]
    fn estimated_balance_saturates_extreme_negative_values() {
        let record = BalanceRecord {
            base_balance: i32::MIN,
            recorded_year: 1,
            recorded_month: 1,
            zero_reminded: false,
        };
        assert_eq!(estimated_balance(&record, u16::MAX, 12), i32::MIN);
    }

    #[test]
    fn metadata_owner_comparison_trims_without_changing_case() {
        assert!(metadata_owned_by(Some("student"), " student "));
        assert!(!metadata_owned_by(Some("Student"), "student"));
        assert!(!metadata_owned_by(None, "student"));
        assert_eq!(normalize_account("  student  "), "student");
    }

    #[test]
    fn evaluate_reminder_enforces_zero_once_and_every_login_arrears() {
        let mut zero_record = BalanceRecord {
            base_balance: 20,
            recorded_year: 2026,
            recorded_month: 3,
            zero_reminded: false,
        };
        // Apr 2026 -> est = 0 -> ZeroOnce regardless of on_login.
        assert_eq!(
            evaluate_reminder(&zero_record, 2026, 4, false),
            (0, BalanceReminder::ZeroOnce)
        );
        zero_record.zero_reminded = true;
        assert_eq!(
            evaluate_reminder(&zero_record, 2026, 4, true),
            (0, BalanceReminder::None)
        );

        // May 2026 -> est = -20 -> EveryLoginArrears only when on_login is true.
        assert_eq!(
            evaluate_reminder(&zero_record, 2026, 5, false),
            (-20, BalanceReminder::None)
        );
        assert_eq!(
            evaluate_reminder(&zero_record, 2026, 5, true),
            (-20, BalanceReminder::EveryLoginArrears)
        );
    }
}
