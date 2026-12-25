//! 政务库常用的测试值：身份证号（GB 11643 校验位）、统一社会信用代码（GB 32100 校验位）、行政区划、性别、民族、
//! 固定电话、邮政编码；以及按中文注释、拼音缩写和全拼认出列的用途。代码表在 `gov.json`。
//! 生成的号码只保证格式和校验位正确，是测试数据。

use std::sync::OnceLock;

use chrono::{Duration, NaiveDate};
use rand::RngExt;
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Gov {
    pub districts: Vec<(String, String)>,
    pub ethnic: Vec<String>,
    pub gender: Vec<String>,
    comment_rules: Vec<(String, String)>,
    name_words: Vec<String>,
}

pub(super) fn gov() -> &'static Gov {
    static GOV: OnceLock<Gov> = OnceLock::new();
    GOV.get_or_init(|| serde_json::from_str(include_str!("gov.json")).expect("gov.json 随程序发布，格式正确"))
}

fn pick<'a, T>(rng: &mut impl rand::Rng, list: &'a [T]) -> &'a T {
    &list[rng.random_range(0..list.len())]
}

/// 身份证号前 17 位的校验位。
pub(super) fn id_check(body: &str) -> char {
    const W: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    let sum: u32 = body.chars().zip(W).map(|(c, w)| c.to_digit(10).unwrap_or(0) * w).sum();
    b"10X98765432"[(sum % 11) as usize] as char
}

/// 18 位身份证号：地址码取内置的区划，出生日期在范围内。
pub(super) fn id_card(rng: &mut impl rand::Rng, from: NaiveDate, to: NaiveDate) -> String {
    let area = &pick(rng, &gov().districts).0;
    let birth = from + Duration::days(rng.random_range(0..=(to - from).num_days()));
    let body = format!("{area}{}{:03}", birth.format("%Y%m%d"), rng.random_range(1..=999));
    let check = id_check(&body);
    format!("{body}{check}")
}

/// 统一社会信用代码用的字符（不含 I、O、Z、S、V）。
const CREDIT_CHARS: &[u8; 31] = b"0123456789ABCDEFGHJKLMNPQRTUWXY";

/// 组织机构代码（GB 11714）前 8 位的校验位。
pub(super) fn org_check(body: &str) -> char {
    const W: [u32; 8] = [3, 7, 9, 10, 5, 8, 4, 2];
    let sum: u32 = body.chars().zip(W).map(|(c, w)| c.to_digit(36).unwrap_or(0) * w).sum();
    match 11 - sum % 11 {
        10 => 'X',
        11 => '0',
        n => char::from_digit(n, 10).unwrap_or('0'),
    }
}

/// 统一社会信用代码前 17 位的校验位。
pub(super) fn credit_check(body: &str) -> char {
    const W: [u32; 17] = [1, 3, 9, 27, 19, 26, 16, 17, 20, 29, 25, 13, 8, 24, 10, 30, 28];
    let sum: u32 = body
        .bytes()
        .zip(W)
        .map(|(b, w)| CREDIT_CHARS.iter().position(|c| *c == b).unwrap_or(0) as u32 * w)
        .sum();
    CREDIT_CHARS[((31 - sum % 31) % 31) as usize] as char
}

/// 18 位统一社会信用代码：登记管理部门 9（市场监管）、机构类别 1（企业）、区划码、组织机构代码、校验位。
pub(super) fn credit_code(rng: &mut impl rand::Rng) -> String {
    let area = &pick(rng, &gov().districts).0;
    let org: String = (0..8).map(|_| char::from_digit(rng.random_range(0..10), 10).unwrap_or('0')).collect();
    let body = format!("91{area}{org}{}", org_check(&org));
    let check = credit_check(&body);
    format!("{body}{check}")
}

/// 区划的代码或名称（内置的省会市辖区）。
pub(super) fn region(rng: &mut impl rand::Rng, name: bool) -> String {
    let (code, n) = pick(rng, &gov().districts);
    if name { n.clone() } else { code.clone() }
}

/// 性别：代码 1、2（GB/T 2261.1）或名称。
pub(super) fn gender(rng: &mut impl rand::Rng, name: bool) -> String {
    let k = rng.random_range(0..2);
    if name { gov().gender[k].clone() } else { (k + 1).to_string() }
}

/// 民族：两位代码（GB/T 3304）或名称；九成是汉族。
pub(super) fn ethnic(rng: &mut impl rand::Rng, name: bool) -> String {
    let list = &gov().ethnic;
    let k = if rng.random_bool(0.9) { 0 } else { rng.random_range(1..list.len()) };
    if name { list[k].clone() } else { format!("{:02}", k + 1) }
}

/// 固定电话：区号加 7 或 8 位号码。
pub(super) fn landline(rng: &mut impl rand::Rng) -> String {
    const AREAS: [&str; 16] = [
        "010", "020", "021", "022", "023", "024", "025", "027", "028", "029", "0411", "0531", "0571", "0731",
        "0755", "0371",
    ];
    let area = *pick(rng, &AREAS);
    let len = if area.len() == 3 { 8 } else { rng.random_range(7..=8) };
    let first = rng.random_range(2..=8);
    let rest: String =
        (1..len).map(|_| char::from_digit(rng.random_range(0..10), 10).unwrap_or('0')).collect();
    format!("{area}-{first}{rest}")
}

/// 11 位手机号：1 开头，第二位 3–9。
pub(super) fn mobile(rng: &mut impl rand::Rng) -> String {
    format!("1{}{:09}", rng.random_range(3..=9), rng.random_range(0..1_000_000_000u32))
}

/// 6 位邮政编码（首位 1–8）。
pub(super) fn post_code(rng: &mut impl rand::Rng) -> String {
    format!("{}{:05}", rng.random_range(1..=8), rng.random_range(0..100_000))
}

/// 列的用途（用于建议生成方式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    IdCard,
    CreditCode,
    Region,
    Ethnic,
    Gender,
    Birth,
    Phone,
    Landline,
    PostCode,
    Address,
    Company,
    Name,
    Money,
    Text,
}

fn role_of(code: &str) -> Option<Role> {
    Some(match code {
        "id_card" => Role::IdCard,
        "credit_code" => Role::CreditCode,
        "region" => Role::Region,
        "ethnic" => Role::Ethnic,
        "gender" => Role::Gender,
        "birth" => Role::Birth,
        "phone" => Role::Phone,
        "landline" => Role::Landline,
        "post_code" => Role::PostCode,
        "address" => Role::Address,
        "company" => Role::Company,
        "name" => Role::Name,
        "money" => Role::Money,
        "text" => Role::Text,
        _ => return None,
    })
}

/// 拼音首字母缩写。
const ABBREVIATIONS: [(&str, Role); 24] = [
    ("SFZH", Role::IdCard),
    ("SFZHM", Role::IdCard),
    ("ZJHM", Role::IdCard),
    ("GMSFHM", Role::IdCard),
    ("TYSHXYDM", Role::CreditCode),
    ("SHXYDM", Role::CreditCode),
    ("XZQH", Role::Region),
    ("XZQHDM", Role::Region),
    ("MZ", Role::Ethnic),
    ("XB", Role::Gender),
    ("CSRQ", Role::Birth),
    ("LXDH", Role::Phone),
    ("SJHM", Role::Phone),
    ("SJH", Role::Phone),
    ("GDDH", Role::Landline),
    ("YZBM", Role::PostCode),
    ("DZ", Role::Address),
    ("ZZ", Role::Address),
    ("JTZZ", Role::Address),
    ("DWMC", Role::Company),
    ("QYMC", Role::Company),
    ("JGMC", Role::Company),
    ("XM", Role::Name),
    ("XMMC", Role::Text),
];

/// 拼音全拼（小写，包含即算）。
const FULL_PINYIN: [(&str, Role); 10] = [
    ("shenfenzheng", Role::IdCard),
    ("xingming", Role::Name),
    ("xingbie", Role::Gender),
    ("minzu", Role::Ethnic),
    ("chushengriqi", Role::Birth),
    ("shouji", Role::Phone),
    ("dianhua", Role::Landline),
    ("youbian", Role::PostCode),
    ("dizhi", Role::Address),
    ("zhuzhi", Role::Address),
];

fn abbreviation(token: &str) -> Option<Role> {
    ABBREVIATIONS.iter().find(|(a, _)| *a == token).map(|(_, r)| *r)
}

/// 按注释、拼音缩写、全拼认出列的用途；第二个值为 true 时该列存名称（列名以 `MC` 结尾或注释含“名称”）而不是代码。
pub(super) fn role(name: &str, comment: Option<&str>) -> Option<(Role, bool)> {
    let upper = name.to_uppercase();
    let g = gov();
    let comment = comment.unwrap_or_default();
    let named = upper.ends_with("MC") || g.name_words.iter().any(|w| comment.contains(w.as_str()));
    if let Some((_, code)) = g.comment_rules.iter().find(|(k, _)| comment.contains(k.as_str())) {
        return role_of(code).map(|r| (r, named));
    }
    let tokens: Vec<&str> = upper.split('_').filter(|t| !t.is_empty()).collect();
    let mut candidates = vec![upper.clone()];
    if let Some(last) = tokens.last() {
        candidates.push(last.to_string());
        // `XB_DM`、`MZ_MC`：代码、名称后缀前面那段
        if matches!(*last, "DM" | "MC") && tokens.len() >= 2 {
            candidates.push(tokens[tokens.len() - 2].to_string());
        }
        // `XBDM`、`MZMC`
        for suffix in ["DM", "MC"] {
            if let Some(stem) = last.strip_suffix(suffix).filter(|s| s.len() >= 2) {
                candidates.push(stem.to_string());
            }
        }
    }
    if let Some(r) = candidates.iter().find_map(|c| abbreviation(c)) {
        return Some((r, named));
    }
    let lower = name.to_lowercase();
    FULL_PINYIN.iter().find(|(p, _)| lower.contains(p)).map(|(_, r)| (*r, named))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_card_check_digit_and_birth() {
        // GB 11643 附录的示例号码
        assert_eq!(id_check("11010519491231002"), 'X');
        let mut rng = rand::rng();
        let (from, to) =
            (NaiveDate::from_ymd_opt(1980, 1, 1).unwrap(), NaiveDate::from_ymd_opt(1990, 12, 31).unwrap());
        for _ in 0..200 {
            let id = id_card(&mut rng, from, to);
            assert_eq!(id.len(), 18);
            assert_eq!(id.chars().last(), Some(id_check(&id[..17])));
            let birth = NaiveDate::parse_from_str(&id[6..14], "%Y%m%d").unwrap();
            assert!(birth >= from && birth <= to, "{id}");
        }
    }

    #[test]
    fn credit_code_check_digits() {
        // 3·1 + 7·2 + 9·3 + 10·4 + 5·5 + 8·6 + 4·7 + 2·8 = 201，11 - 201 % 11 = 8
        assert_eq!(org_check("12345678"), '8');
        let mut rng = rand::rng();
        for _ in 0..200 {
            let c = credit_code(&mut rng);
            assert_eq!(c.len(), 18, "{c}");
            assert!(c.bytes().all(|b| CREDIT_CHARS.contains(&b)), "{c}");
            assert_eq!(c.chars().nth(16), Some(org_check(&c[8..16])), "{c}");
            assert_eq!(c.chars().last(), Some(credit_check(&c[..17])), "{c}");
        }
    }

    #[test]
    fn codes_and_numbers_have_the_right_shape() {
        let mut rng = rand::rng();
        for _ in 0..100 {
            assert!(["1", "2"].contains(&gender(&mut rng, false).as_str()));
            let e = ethnic(&mut rng, false);
            assert!(e.len() == 2 && (1..=56).contains(&e.parse::<u32>().unwrap()), "{e}");
            assert_eq!(region(&mut rng, false).len(), 6);
            assert_eq!(post_code(&mut rng).len(), 6);
            let m = mobile(&mut rng);
            assert!(m.len() == 11 && m.starts_with('1') && m.chars().all(|c| c.is_ascii_digit()), "{m}");
            let l = landline(&mut rng);
            let (area, num) = l.split_once('-').unwrap();
            assert!(area.starts_with('0') && (7..=8).contains(&num.len()), "{l}");
        }
        assert_eq!(gov().ethnic.len(), 56);
    }

    #[test]
    fn roles_from_comment_abbreviation_and_pinyin() {
        let gov = gov();
        // 中文关键字从 gov.json 取，源码里不写中文
        let (id_word, _) = gov.comment_rules.iter().find(|(_, c)| c == "id_card").unwrap();
        assert_eq!(role("ZJ", Some(id_word.as_str())), Some((Role::IdCard, false)));
        assert_eq!(role("SFZH", None), Some((Role::IdCard, false)));
        assert_eq!(role("RY_XM", None), Some((Role::Name, false)));
        assert_eq!(role("XB_DM", None), Some((Role::Gender, false)));
        assert_eq!(role("MZMC", None), Some((Role::Ethnic, true)));
        assert_eq!(role("TYSHXYDM", None), Some((Role::CreditCode, false)));
        assert_eq!(role("xingming", None), Some((Role::Name, false)));
        assert_eq!(role("home_dizhi", None), Some((Role::Address, false)));
        assert_eq!(role("XMMC", None), Some((Role::Text, true)), "项目名称不是姓名");
        assert_eq!(role("order_total", None), None);
    }
}
