//! 测试数据生成：按列选生成方式（按列名和类型给出建议），先预览几行，确认后生成到临时 CSV，
//! 交给导入任务按批写入（进度、取消、出错处理都和导入相同）。
//!
//! 正则生成限制复杂度：表达式最长 200 字符，重复次数上限 16，每个值最长 4000 字符（避免 `.*` 一类的
//! 写法生成超长串占满内存）。
//!
//! 约束：不能为空的列不能选 NULL、不能跳过（除非有默认值或自增）；单列的主键、唯一约束、唯一索引生成时去重；
//! 可空的列可设空值比例。政务常用的值和按中文注释、拼音列名的建议见 `gov`。
//! “查询取值”在当前连接上执行一条只读查询，取第一列的不同值（最多 1 万个），之后按“从列表选”生成。

mod batch;
mod gov;

pub use batch::{FakeBatchRequest, FakeBatchSuggestion, FakeBatchTable};

use std::collections::HashSet;

use std::io::Write;
use std::sync::Arc;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use datluma_core::schema::{Column, Table};
use datluma_core::{Error, Lang, LogicalType, Result, Value, current_lang, msg};
use datluma_dialect::WriteMode;
use fake::Fake;
use fake::faker::address::raw::{CityName, StreetName};
use fake::faker::company::raw::CompanyName;
use fake::faker::internet::raw::SafeEmail;
use fake::faker::lorem::raw::Words;
use fake::faker::name::raw::Name;
use fake::faker::phone_number::raw::CellNumber;
use fake::locales::{EN, ZH_CN};
use rand::RngExt;
use serde::{Deserialize, Serialize};

use crate::import::{ColumnMapping, FileOptions, ImportRequest, OnError, Transaction};
use crate::service::Service;
use crate::task::FileSource;

/// 一次最多生成的行数。
pub const MAX_ROWS: u64 = 1_000_000;
/// 预览的行数。
const PREVIEW_ROWS: usize = 10;
const REGEX_MAX_LEN: usize = 200;
const REGEX_MAX_REPEAT: u32 = 16;
const VALUE_MAX_CHARS: usize = 4000;

/// 一列的生成方式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Generator {
    /// 不写这一列（用默认值、自增）。
    Skip,
    Null,
    Fixed {
        value: String,
    },
    /// 递增序列：start、start+step……
    Sequence {
        start: i64,
        step: i64,
    },
    IntRange {
        min: i64,
        max: i64,
    },
    DecimalRange {
        min: f64,
        max: f64,
        scale: u32,
    },
    Bool,
    /// 几个词组成的文本，长度在范围内。
    Text {
        min_len: usize,
        max_len: usize,
    },
    Name,
    Email,
    Phone,
    City,
    Address,
    Company,
    Uuid,
    DateRange {
        from: NaiveDate,
        to: NaiveDate,
    },
    DateTimeRange {
        from: NaiveDateTime,
        to: NaiveDateTime,
    },
    /// 从给定的值里随机取。
    Pick {
        values: Vec<String>,
    },
    Regex {
        pattern: String,
    },
    /// 18 位身份证号，出生日期在范围内。
    IdCard {
        from: NaiveDate,
        to: NaiveDate,
    },
    /// 18 位统一社会信用代码。
    CreditCode,
    /// 行政区划代码或名称。
    Region {
        #[serde(default)]
        name: bool,
    },
    /// 性别代码（1、2）或名称。
    Gender {
        #[serde(default)]
        name: bool,
    },
    /// 民族代码（两位）或名称。
    Ethnic {
        #[serde(default)]
        name: bool,
    },
    Landline,
    PostCode,
    /// 存在字符型列里的日期，格式见 `CHAR_DATE_FORMATS`。
    CharDate {
        from: NaiveDate,
        to: NaiveDate,
        format: String,
    },
    /// 从一条只读查询的第一列取值。
    Query {
        sql: String,
    },
    /// 引用父表（只用于多表生成）：取父表中已有的键，父表在本次一起生成时含新生成的行。
    /// 同一个外键的几列取父表的同一行。
    Reference {
        table: String,
        column: String,
    },
}

/// 字符型日期的格式：界面上的写法和 chrono 的写法。
const CHAR_DATE_FORMATS: [(&str, &str); 4] = [
    ("yyyymmdd", "%Y%m%d"),
    ("yyyy-mm-dd", "%Y-%m-%d"),
    ("yyyymmddhhmiss", "%Y%m%d%H%M%S"),
    ("yyyy-mm-dd hh:mi:ss", "%Y-%m-%d %H:%M:%S"),
];
/// “查询取值”最多取的不同值个数。
const QUERY_MAX_VALUES: usize = 10_000;
/// 去重时一个值最多重抽几次。
const UNIQUE_RETRIES: usize = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakeColumn {
    pub name: String,
    #[serde(rename = "gen")]
    pub generator: Generator,
    /// 空值比例（0–100），只对可空的列有效。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub null_ratio: u8,
}

fn is_zero(n: &u8) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Deserialize)]
pub struct FakeRequest {
    pub profile_id: String,
    #[serde(default)]
    pub catalog: Option<String>,
    pub schema: String,
    pub table: String,
    #[serde(default)]
    pub rows: u64,
    pub columns: Vec<FakeColumn>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FakePreview {
    pub columns: Vec<String>,
    /// 生成的文本；NULL 为 None。
    pub rows: Vec<Vec<Option<String>>>,
}

/// 编译好的生成器。
enum Compiled {
    Skip,
    Plain(Generator),
    Regex(Box<rand_regex::Regex>),
    /// 取第 `group` 个取值池中本行选中那一行的第 `pos` 列。
    Reference {
        group: usize,
        pos: usize,
    },
}

/// 一个外键的取值池：父表的若干列，每行一组键值。
#[derive(Debug, Clone, Default)]
pub(crate) struct Pool {
    pub rows: Vec<Vec<String>>,
}

/// 引用列属于哪个取值池、是池中的第几列。
pub(crate) type RefSlots = std::collections::HashMap<String, (usize, usize)>;

fn compile(g: &Generator) -> Result<Compiled> {
    Ok(match g {
        Generator::Skip => Compiled::Skip,
        Generator::Regex { pattern } => {
            if pattern.chars().count() > REGEX_MAX_LEN {
                return Err(Error::invalid(msg!("fake.regex_too_long", max = REGEX_MAX_LEN)));
            }
            let r = rand_regex::Regex::compile(pattern, REGEX_MAX_REPEAT)
                .map_err(|e| Error::invalid(msg!("fake.bad_regex", error = e)))?;
            Compiled::Regex(Box::new(r))
        }
        Generator::IntRange { min, max } if min > max => {
            return Err(Error::invalid(msg!("fake.bad_range")));
        }
        Generator::DecimalRange { min, max, .. } if min > max || !min.is_finite() || !max.is_finite() => {
            return Err(Error::invalid(msg!("fake.bad_range")));
        }
        Generator::Text { min_len, max_len } if min_len > max_len => {
            return Err(Error::invalid(msg!("fake.bad_range")));
        }
        Generator::DateRange { from, to } if from > to => return Err(Error::invalid(msg!("fake.bad_range"))),
        Generator::DateTimeRange { from, to } if from > to => {
            return Err(Error::invalid(msg!("fake.bad_range")));
        }
        Generator::Pick { values } if values.is_empty() => {
            return Err(Error::invalid(msg!("fake.empty_pick")));
        }
        Generator::IdCard { from, to } | Generator::CharDate { from, to, .. } if from > to => {
            return Err(Error::invalid(msg!("fake.bad_range")));
        }
        Generator::CharDate { format, .. } if !CHAR_DATE_FORMATS.iter().any(|(f, _)| f == format) => {
            return Err(Error::invalid(msg!("fake.bad_date_format", format = format)));
        }
        // 查询取值在编译前已换成“从列表选”
        Generator::Query { .. } => return Err(Error::internal("query generator not resolved")),
        // 引用父表在 `plan` 中按取值池编译
        Generator::Reference { .. } => return Err(Error::invalid(msg!("fake.reference_batch_only"))),
        g => Compiled::Plain(g.clone()),
    })
}

/// 文本列的长度上限（字符数）。
fn max_chars(col: &Column) -> Option<usize> {
    match col.data_type.logical {
        LogicalType::Char { len: Some(n) } | LogicalType::VarChar { len: Some(n) } => Some(n as usize),
        _ => None,
    }
}

/// 截到列长。达梦、Oracle、Db2 等默认按字节计长，所以按 UTF-8 字节数截（按字符计长的库里中文值会短一些）。
fn truncate(s: String, max: Option<usize>) -> String {
    let Some(max) = max else {
        return if s.chars().count() <= VALUE_MAX_CHARS {
            s
        } else {
            s.chars().take(VALUE_MAX_CHARS).collect()
        };
    };
    let max = max.min(VALUE_MAX_CHARS);
    if s.len() <= max {
        return s;
    }
    let mut out = String::new();
    for c in s.chars() {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

/// 第 `i` 行（从 0 起）这一列的值；NULL 为 None。
fn generate(c: &Compiled, col: &Column, i: u64, rng: &mut impl rand::Rng) -> Option<String> {
    let zh = current_lang() == Lang::ZhCn;
    let g = match c {
        Compiled::Skip | Compiled::Reference { .. } => return None,
        Compiled::Regex(r) => return Some(truncate(rng.sample::<String, _>(r.as_ref()), max_chars(col))),
        Compiled::Plain(g) => g,
    };
    let s = match g {
        Generator::Skip | Generator::Null => return None,
        Generator::Fixed { value } => value.clone(),
        Generator::Sequence { start, step } => {
            start.saturating_add(step.saturating_mul(i as i64)).to_string()
        }
        Generator::IntRange { min, max } => rng.random_range(*min..=*max).to_string(),
        Generator::DecimalRange { min, max, scale } => {
            let v = if min == max { *min } else { rng.random_range(*min..*max) };
            format!("{v:.*}", (*scale).min(12) as usize)
        }
        Generator::Bool => (if rng.random_bool(0.5) { "1" } else { "0" }).to_string(),
        Generator::Text { min_len, max_len } => {
            let want = rng.random_range(*min_len..=*max_len);
            let mut out = String::new();
            while out.chars().count() < want {
                let words: Vec<String> = if zh {
                    Words(ZH_CN, 1..4).fake_with_rng(rng)
                } else {
                    Words(EN, 1..4).fake_with_rng(rng)
                };
                out.push_str(&words.join(if zh { "" } else { " " }));
                if !zh {
                    out.push(' ');
                }
            }
            out.chars().take(want).collect::<String>().trim_end().to_string()
        }
        Generator::Name => {
            if zh {
                Name(ZH_CN).fake_with_rng(rng)
            } else {
                Name(EN).fake_with_rng(rng)
            }
        }
        Generator::Email => SafeEmail(EN).fake_with_rng(rng),
        // fake 库的中文手机号是美国格式，自己生成
        Generator::Phone => {
            if zh {
                gov::mobile(rng)
            } else {
                CellNumber(EN).fake_with_rng(rng)
            }
        }
        Generator::City => {
            if zh {
                CityName(ZH_CN).fake_with_rng(rng)
            } else {
                CityName(EN).fake_with_rng(rng)
            }
        }
        Generator::Address => {
            if zh {
                let (city, street): (String, String) =
                    (CityName(ZH_CN).fake_with_rng(rng), StreetName(ZH_CN).fake_with_rng(rng));
                format!("{city}{street}{}{}", rng.random_range(1..=999), '号')
            } else {
                let street: String = StreetName(EN).fake_with_rng(rng);
                let city: String = CityName(EN).fake_with_rng(rng);
                format!("{} {street}, {city}", rng.random_range(1..=999))
            }
        }
        Generator::Company => {
            if zh {
                CompanyName(ZH_CN).fake_with_rng(rng)
            } else {
                CompanyName(EN).fake_with_rng(rng)
            }
        }
        Generator::Uuid => uuid::Uuid::new_v4().to_string(),
        Generator::DateRange { from, to } => {
            let days = (*to - *from).num_days();
            (*from + Duration::days(rng.random_range(0..=days))).format("%Y-%m-%d").to_string()
        }
        Generator::DateTimeRange { from, to } => {
            let secs = (*to - *from).num_seconds();
            (*from + Duration::seconds(rng.random_range(0..=secs))).format("%Y-%m-%d %H:%M:%S").to_string()
        }
        Generator::Pick { values } => values[rng.random_range(0..values.len())].clone(),
        Generator::IdCard { from, to } => gov::id_card(rng, *from, *to),
        Generator::CreditCode => gov::credit_code(rng),
        Generator::Region { name } => gov::region(rng, *name),
        Generator::Gender { name } => gov::gender(rng, *name),
        Generator::Ethnic { name } => gov::ethnic(rng, *name),
        Generator::Landline => gov::landline(rng),
        Generator::PostCode => gov::post_code(rng),
        Generator::CharDate { from, to, format } => {
            let pattern = CHAR_DATE_FORMATS.iter().find(|(f, _)| f == format).map_or("%Y%m%d", |(_, p)| p);
            let secs = (*to - *from).num_seconds() + 86_399;
            let at =
                from.and_hms_opt(0, 0, 0).expect("合法时间") + Duration::seconds(rng.random_range(0..=secs));
            at.format(pattern).to_string()
        }
        Generator::Regex { .. } | Generator::Query { .. } | Generator::Reference { .. } => {
            unreachable!("已编译")
        }
    };
    Some(truncate(s, max_chars(col)))
}

/// 按列名和类型建议的生成方式。`next_key` 是单列整数主键的下一个值（现有最大值加一）。
/// 整数或不带小数的定点数（Oracle、达梦的 `NUMBER(p)`、`DECIMAL(p,0)`）：主键可以用序列。
fn integral(t: &LogicalType) -> bool {
    matches!(
        t,
        LogicalType::Int { .. }
            | LogicalType::UInt { .. }
            | LogicalType::Decimal { scale: Some(0), .. }
            | LogicalType::Decimal { precision: Some(_), scale: None }
    )
}

pub fn suggest(table: &Table, next_key: Option<i64>) -> Vec<FakeColumn> {
    let pk: Vec<&str> = table
        .primary_key
        .as_ref()
        .map(|p| p.columns.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let today = chrono::Local::now().date_naive();
    let year_ago = today - Duration::days(365);
    table
        .columns
        .iter()
        .map(|c| {
            let name = c.name.to_lowercase();
            let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
            let is_pk = pk.contains(&c.name.as_str());
            let special = if c.generated.is_some() || c.auto_increment || is_pk {
                None
            } else {
                check_suggestion(table, c).or_else(|| gov_suggestion(c, today))
            };
            let generator = match &c.data_type.logical {
                _ if c.generated.is_some() || c.auto_increment => Generator::Skip,
                _ if special.is_some() => special.clone().expect("刚判断过"),
                l if is_pk && integral(l) => Generator::Sequence { start: next_key.unwrap_or(1), step: 1 },
                LogicalType::Int { bits } | LogicalType::UInt { bits } => {
                    let max = match bits {
                        8 => 100,
                        16 => 10_000,
                        _ => 100_000,
                    };
                    if has(&["age"]) {
                        Generator::IntRange { min: 18, max: 70 }
                    } else if has(&["status", "type", "flag", "state", "level"]) {
                        Generator::IntRange { min: 0, max: 3 }
                    } else {
                        Generator::IntRange { min: 0, max }
                    }
                }
                LogicalType::Float { .. } => Generator::DecimalRange { min: 0.0, max: 1000.0, scale: 2 },
                // NUMBER(p) 不写小数位就是整数
                LogicalType::Decimal { precision, scale } => Generator::DecimalRange {
                    min: 0.0,
                    max: 10_000.0,
                    scale: scale.unwrap_or(if precision.is_some() { 0 } else { 2 }).clamp(0, 6) as u32,
                },
                LogicalType::Bool => Generator::Bool,
                LogicalType::Uuid => Generator::Uuid,
                LogicalType::Date => Generator::DateRange { from: year_ago, to: today },
                LogicalType::Timestamp { .. } => Generator::DateTimeRange {
                    from: year_ago.and_hms_opt(0, 0, 0).expect("合法时间"),
                    to: today.and_hms_opt(23, 59, 59).expect("合法时间"),
                },
                LogicalType::Char { .. } | LogicalType::VarChar { .. } | LogicalType::Text => {
                    let len = max_chars(c);
                    if is_pk {
                        if len.is_none_or(|n| n >= 36) {
                            Generator::Uuid
                        } else {
                            Generator::Regex { pattern: format!("[A-Z0-9]{{{}}}", len.unwrap_or(8).min(16)) }
                        }
                    } else if has(&["email", "mail"]) {
                        Generator::Email
                    } else if has(&["phone", "mobile", "tel"]) {
                        Generator::Phone
                    } else if has(&["company", "corp", "org"]) {
                        Generator::Company
                    } else if has(&["address", "addr"]) {
                        Generator::Address
                    } else if has(&["city"]) {
                        Generator::City
                    } else if has(&["name", "user", "author", "owner", "contact"]) {
                        Generator::Name
                    } else if has(&["code", "no", "sn"]) {
                        Generator::Regex {
                            pattern: format!("[A-Z]{{2}}[0-9]{{{}}}", len.unwrap_or(8).clamp(3, 10) - 2),
                        }
                    } else {
                        Generator::Text { min_len: 4, max_len: len.unwrap_or(40).clamp(4, 40) }
                    }
                }
                // 二进制、JSON、时间间隔等：留空
                _ if c.nullable => Generator::Null,
                _ => Generator::Skip,
            };
            FakeColumn { name: c.name.clone(), generator, null_ratio: 0 }
        })
        .collect()
}

fn is_text(c: &Column) -> bool {
    matches!(c.data_type.logical, LogicalType::Char { .. } | LogicalType::VarChar { .. } | LogicalType::Text)
}

fn is_number(c: &Column) -> bool {
    matches!(
        c.data_type.logical,
        LogicalType::Int { .. }
            | LogicalType::UInt { .. }
            | LogicalType::Decimal { .. }
            | LogicalType::Float { .. }
    )
}

/// 按中文注释、拼音列名认出的政务常用列；类型或长度对不上时不建议。
fn gov_suggestion(c: &Column, today: NaiveDate) -> Option<Generator> {
    use gov::Role;
    let (role, named) = gov::role(&c.name, c.comment.as_deref())?;
    let len = max_chars(c);
    let fits = |n: usize| is_text(c) && len.is_none_or(|l| l >= n);
    let born = (NaiveDate::from_ymd_opt(1950, 1, 1)?, today - Duration::days(18 * 365));
    Some(match role {
        Role::IdCard if fits(18) => Generator::IdCard { from: born.0, to: born.1 },
        Role::CreditCode if fits(18) => Generator::CreditCode,
        Role::Region if is_number(c) || fits(6) => Generator::Region { name: named && is_text(c) },
        Role::Gender if is_number(c) || fits(1) => Generator::Gender { name: named && is_text(c) },
        Role::Ethnic if is_number(c) || fits(2) => Generator::Ethnic { name: named && is_text(c) },
        Role::Birth => match c.data_type.logical {
            LogicalType::Date => Generator::DateRange { from: born.0, to: born.1 },
            _ if fits(10) => Generator::CharDate { from: born.0, to: born.1, format: "yyyy-mm-dd".into() },
            _ if fits(8) => Generator::CharDate { from: born.0, to: born.1, format: "yyyymmdd".into() },
            _ => return None,
        },
        Role::Phone if fits(11) => Generator::Phone,
        Role::Landline if fits(13) => Generator::Landline,
        Role::PostCode if fits(6) => Generator::PostCode,
        Role::Address if fits(10) => Generator::Address,
        Role::Company if fits(6) => Generator::Company,
        Role::Name if fits(2) => Generator::Name,
        Role::Money if is_number(c) => Generator::DecimalRange { min: 0.0, max: 10_000.0, scale: 2 },
        Role::Text if is_text(c) => Generator::Text { min_len: 2, max_len: len.unwrap_or(40).clamp(2, 40) },
        _ => return None,
    })
}

/// 检查约束是 `列 IN (…)` 或 `列 BETWEEN a AND b` 时，按它取值。
fn check_suggestion(table: &Table, c: &Column) -> Option<Generator> {
    table.checks.iter().find_map(|k| check_values(&k.expression, &c.name))
}

/// 去掉外层括号和标识符引号后解析简单的检查约束。
fn check_values(expr: &str, column: &str) -> Option<Generator> {
    let mut e = expr.trim();
    while e.starts_with('(') && e.ends_with(')') {
        e = e[1..e.len() - 1].trim();
    }
    let unquote = |s: &str| s.trim().trim_matches(|c| matches!(c, '"' | '`' | '[' | ']')).to_string();
    let upper = e.to_uppercase();
    if let Some(at) = upper.find(" IN ") {
        if !unquote(&e[..at]).eq_ignore_ascii_case(column) {
            return None;
        }
        let list = e[at + 4..].trim().strip_prefix('(')?.strip_suffix(')')?;
        let values: Vec<String> = list
            .split(',')
            .map(|v| v.trim().trim_matches('\'').to_string())
            .filter(|v| !v.is_empty())
            .collect();
        return (!values.is_empty()).then_some(Generator::Pick { values });
    }
    let at = upper.find(" BETWEEN ")?;
    if !unquote(&e[..at]).eq_ignore_ascii_case(column) {
        return None;
    }
    let rest = &e[at + 9..];
    let and = rest.to_uppercase().find(" AND ")?;
    let (min, max) = (rest[..and].trim().parse().ok()?, rest[and + 5..].trim().parse().ok()?);
    (min <= max).then_some(Generator::IntRange { min, max })
}

/// 要写入的一列：生成器、空值比例、单列唯一时已生成的值。
struct Planned<'a> {
    col: &'a Column,
    compiled: Compiled,
    nulls: f64,
    seen: Option<HashSet<String>>,
}

impl Planned<'_> {
    /// 第 `i` 行的值；唯一的文本列重抽仍重复时在值后加 `_行号`，其他类型或超出列长时报错。
    /// `chosen` 是本行在各取值池中选中的行。
    fn next(
        &mut self,
        i: u64,
        rng: &mut impl rand::Rng,
        pools: &[Pool],
        chosen: &[usize],
    ) -> Result<Option<String>> {
        if self.nulls > 0.0 && rng.random_bool(self.nulls) {
            return Ok(None);
        }
        if let Compiled::Reference { group, pos } = self.compiled {
            return Ok(pools.get(group).and_then(|p| p.rows.get(chosen[group])).map(|r| r[pos].clone()));
        }
        let first = generate(&self.compiled, self.col, i, rng);
        let Some(seen) = self.seen.as_mut() else { return Ok(first) };
        let Some(mut v) = first else { return Ok(None) };
        for _ in 0..UNIQUE_RETRIES {
            if !seen.contains(&v) {
                break;
            }
            v = generate(&self.compiled, self.col, i, rng).unwrap_or(v);
        }
        if seen.contains(&v) {
            v = format!("{v}_{i}");
            if !is_text(self.col)
                || seen.contains(&v)
                || max_chars(self.col).is_some_and(|m| v.chars().count() > m)
            {
                return Err(Error::invalid(msg!("fake.unique_exhausted", column = self.col.name)));
            }
        }
        seen.insert(v.clone());
        Ok(Some(v))
    }
}

/// 单列的主键、唯一约束、唯一索引涉及的列。
fn unique_columns(t: &Table) -> HashSet<&str> {
    let pk = t.primary_key.iter().map(|p| &p.columns);
    let uk = t.uniques.iter().map(|u| &u.columns);
    let mut out: HashSet<&str> = pk.chain(uk).filter(|c| c.len() == 1).map(|c| c[0].as_str()).collect();
    out.extend(
        t.indexes.iter().filter(|i| i.unique && i.columns.len() == 1).map(|i| i.columns[0].name.as_str()),
    );
    out
}

/// 按请求编译各列；返回要写入的列（跳过的不写）。不能为空的列选了 NULL、空值比例或跳过（没有默认值、不是自增）时报错。
fn plan<'a>(table: &'a Table, columns: &[FakeColumn]) -> Result<Vec<Planned<'a>>> {
    plan_with(table, columns, None)
}

/// 同 `plan`；多表生成时 `refs` 给出引用列所在的取值池。
fn plan_with<'a>(
    table: &'a Table,
    columns: &[FakeColumn],
    refs: Option<&RefSlots>,
) -> Result<Vec<Planned<'a>>> {
    let unique = unique_columns(table);
    let mut out = Vec::new();
    for fc in columns {
        let col = table
            .columns
            .iter()
            .find(|c| c.name == fc.name)
            .ok_or_else(|| Error::invalid(msg!("fake.unknown_column", name = fc.name)))?;
        let filled = col.default.is_some() || col.auto_increment || col.generated.is_some();
        let empty = match fc.generator {
            Generator::Null => true,
            Generator::Skip => !filled,
            _ => fc.null_ratio > 0,
        };
        if !col.nullable && empty {
            return Err(Error::invalid(msg!("fake.not_null", column = col.name)));
        }
        let compiled = match (&fc.generator, refs) {
            (Generator::Reference { .. }, Some(slots)) => {
                let (group, pos) =
                    slots.get(&fc.name).copied().ok_or_else(|| Error::internal("reference not planned"))?;
                Compiled::Reference { group, pos }
            }
            (g, _) => compile(g)?,
        };
        if matches!(compiled, Compiled::Skip) {
            continue;
        }
        // 递增序列、UUID 本身不重复
        // 引用列取父表的键，不去重
        let dedupe = unique.contains(col.name.as_str())
            && !matches!(
                fc.generator,
                Generator::Sequence { .. } | Generator::Uuid | Generator::Null | Generator::Reference { .. }
            );
        let nulls = if col.nullable { f64::from(fc.null_ratio.min(100)) / 100.0 } else { 0.0 };
        out.push(Planned { col, compiled, nulls, seen: dedupe.then(HashSet::new) });
    }
    if out.is_empty() {
        return Err(Error::invalid(msg!("fake.no_columns")));
    }
    Ok(out)
}

/// 查询结果里的一个值写成文本；NULL、二进制等取不到文本的为 None。
fn value_text(v: &Value) -> Option<String> {
    Some(match v {
        Value::Bool(b) => (if *b { "1" } else { "0" }).to_string(),
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Decimal(s) | Value::String(s) | Value::Interval(s) => s.clone(),
        Value::Date(d) => d.to_string(),
        Value::DateTime(d) => d.format("%Y-%m-%d %H:%M:%S").to_string(),
        Value::Uuid(u) => u.to_string(),
        _ => return None,
    })
}

impl Service {
    /// 把“查询取值”换成“从列表选”：在当前连接上执行只读查询（过执行策略），取第一列的不同值。
    async fn resolve_queries(
        &self,
        profile: &crate::profile::Profile,
        columns: &[FakeColumn],
    ) -> Result<Vec<FakeColumn>> {
        let mut out = columns.to_vec();
        for c in out.iter_mut() {
            let Generator::Query { sql } = &c.generator else { continue };
            let dialect = self.metadata.dialect(profile).await?;
            let one = crate::ai::read_only_statement(&dialect, sql)?;
            let (_, rows) = self.read_rows(profile, &one, QUERY_MAX_VALUES * 4).await?;
            let mut seen = HashSet::new();
            let values: Vec<String> = rows
                .iter()
                .filter_map(|r| r.first().and_then(value_text))
                .filter(|v| seen.insert(v.clone()))
                .take(QUERY_MAX_VALUES)
                .collect();
            if values.is_empty() {
                return Err(Error::invalid(msg!("fake.query_empty", column = c.name)));
            }
            c.generator = Generator::Pick { values };
        }
        Ok(out)
    }

    async fn fake_table(
        &self,
        req_profile: &str,
        catalog: Option<&str>,
        schema: &str,
        table: &str,
    ) -> Result<(crate::profile::Profile, Table)> {
        let profile = self.scoped_profile(req_profile, catalog)?;
        let t = self.metadata.tables(&profile, schema, Some(table)).await?.into_iter().next().ok_or_else(
            || Error::not_found(msg!("noun.object", kind = "table", name = format!("{schema}.{table}"))),
        )?;
        Ok((profile, t))
    }

    /// 建议的生成方式。单列整数主键时读一次现有最大值，序列从它之后开始。
    pub async fn fake_suggest(
        &self,
        profile_id: &str,
        catalog: Option<&str>,
        schema: &str,
        table: &str,
    ) -> Result<Vec<FakeColumn>> {
        let (profile, t) = self.fake_table(profile_id, catalog, schema, table).await?;
        let mut next = None;
        if let Some(pk) = t.primary_key.as_ref().filter(|p| p.columns.len() == 1) {
            let col = t.columns.iter().find(|c| c.name == pk.columns[0]);
            if col.is_some_and(|c| integral(&c.data_type.logical) && !c.auto_increment) {
                let dialect = self.metadata.dialect(&profile).await?;
                let sql = format!(
                    "SELECT MAX({}) FROM {}",
                    dialect.quote_ident(&pk.columns[0]),
                    dialect.qualified(Some(schema), table)
                );
                if let Ok((_, rows)) = self.read_rows(&profile, &sql, 1).await {
                    next = rows.first().and_then(|r| r.first()).map(|v| match v {
                        Value::Int(n) => n + 1,
                        Value::UInt(n) => *n as i64 + 1,
                        Value::Decimal(s) | Value::String(s) => {
                            s.parse::<f64>().map(|f| f as i64 + 1).unwrap_or(1)
                        }
                        _ => 1,
                    });
                }
            }
        }
        Ok(suggest(&t, next))
    }

    /// 预览几行（不写库）。
    pub async fn fake_preview(&self, req: &FakeRequest) -> Result<FakePreview> {
        let (profile, t) =
            self.fake_table(&req.profile_id, req.catalog.as_deref(), &req.schema, &req.table).await?;
        let mut columns = self.resolve_queries(&profile, &req.columns).await?;
        // 预览不读父表：引用列显示引用的位置
        for c in columns.iter_mut() {
            if let Generator::Reference { table, column } = &c.generator {
                c.generator = Generator::Fixed { value: format!("→ {table}.{column}") };
            }
        }
        let mut cols = plan(&t, &columns)?;
        let mut rng = rand::rng();
        let mut rows = Vec::new();
        for i in 0..PREVIEW_ROWS as u64 {
            rows.push(cols.iter_mut().map(|c| c.next(i, &mut rng, &[], &[])).collect::<Result<Vec<_>>>()?);
        }
        Ok(FakePreview { columns: cols.iter().map(|c| c.col.name.clone()).collect(), rows })
    }

    /// 生成到临时 CSV，再交给导入任务写入。返回任务 id。
    pub async fn start_fake(self: &Arc<Self>, req: FakeRequest) -> Result<String> {
        if req.rows == 0 || req.rows > MAX_ROWS {
            return Err(Error::invalid(msg!("fake.bad_rows", max = MAX_ROWS)));
        }
        let (profile, t) =
            self.fake_table(&req.profile_id, req.catalog.as_deref(), &req.schema, &req.table).await?;
        let columns = self.resolve_queries(&profile, &req.columns).await?;
        // 先检查一遍（表达式、范围、非空），再进阻塞线程
        let names: Vec<String> = plan(&t, &columns)?.iter().map(|c| c.col.name.clone()).collect();
        let (id, path) = self.tasks.begin_upload()?;
        let (table, rows) = (t.clone(), req.rows);
        let size = tokio::task::spawn_blocking(move || -> Result<u64> {
            let mut cols = plan(&table, &columns)?;
            let io = |e: std::io::Error| Error::internal(msg!("export.write_failed", error = e));
            let mut out =
                csv::Writer::from_writer(std::io::BufWriter::new(std::fs::File::create(&path).map_err(io)?));
            let csv_err = |e: csv::Error| Error::internal(msg!("export.write_failed", error = e));
            out.write_record(cols.iter().map(|c| c.col.name.as_str())).map_err(csv_err)?;
            let mut rng = rand::rng();
            for i in 0..rows {
                let rec: Vec<String> = cols
                    .iter_mut()
                    .map(|c| c.next(i, &mut rng, &[], &[]).map(Option::unwrap_or_default))
                    .collect::<Result<_>>()?;
                out.write_record(&rec).map_err(csv_err)?;
            }
            let mut w = out.into_inner().map_err(|e| io(e.into_error()))?;
            w.flush().map_err(io)?;
            Ok(std::fs::metadata(&path).map_err(io)?.len())
        })
        .await
        .map_err(|e| Error::internal(e.to_string()))??;
        self.tasks.finish_upload(&id, &format!("{}-testdata.csv", req.table), size)?;
        let import = ImportRequest {
            profile_id: req.profile_id,
            catalog: req.catalog,
            source: FileSource::Upload { upload: id },
            file: FileOptions { delimiter: Some(','), ..FileOptions::csv() },
            schema: req.schema,
            table: req.table,
            create: None,
            mapping: names
                .into_iter()
                .enumerate()
                .map(|(source, target)| ColumnMapping { source, target })
                .collect(),
            mode: WriteMode::Append,
            transaction: Transaction::Batch,
            batch_size: crate::import::DEFAULT_BATCH,
            on_error: OnError::Stop,
            empty_as_string: false,
        };
        self.start_import(import, false).await
    }
}

/// AI 建议的一列生成方式。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AiFakeColumn {
    pub name: String,
    #[serde(rename = "gen")]
    pub generator: Generator,
    pub reason: String,
}

/// AI 给的“从列表选”最多保留几个值。
const AI_PICK_MAX: usize = 200;

/// 告诉模型可用的生成方式和参数格式（与 `Generator` 的 JSON 一致）。
pub(crate) const AI_KINDS: &str = r#"Generators (JSON objects, "kind" plus parameters):
{"kind":"skip"} leave the column out (default or auto increment)
{"kind":"null"}
{"kind":"fixed","value":"<text>"}
{"kind":"sequence","start":1,"step":1}
{"kind":"int_range","min":0,"max":100}
{"kind":"decimal_range","min":0.0,"max":100.0,"scale":2}
{"kind":"bool"}
{"kind":"text","min_len":5,"max_len":20}
{"kind":"name"} {"kind":"email"} {"kind":"phone"} {"kind":"city"} {"kind":"address"} {"kind":"company"} {"kind":"uuid"}
{"kind":"date_range","from":"2020-01-01","to":"2025-12-31"}
{"kind":"date_time_range","from":"2020-01-01T00:00:00","to":"2025-12-31T23:59:59"}
{"kind":"pick","values":["A","B"]} random value from the list (code values, statuses, units...); repeat a value to make it more frequent
{"kind":"regex","pattern":"[A-Z]{2}[0-9]{6}"}
{"kind":"id_card","from":"1960-01-01","to":"2005-12-31"} Chinese 18-digit resident ID, birth date in range
{"kind":"credit_code"} Chinese unified social credit code
{"kind":"region","name":false} administrative division code (name:true for the name)
{"kind":"gender","name":false} code 1/2 (name:true for the name)
{"kind":"ethnic","name":false} two-digit ethnic group code (name:true for the name)
{"kind":"landline"} {"kind":"post_code"}
{"kind":"char_date","from":"2020-01-01","to":"2025-12-31","format":"yyyymmdd"} date stored as text; format is one of yyyymmdd, yyyy-mm-dd, yyyymmddhhmiss, yyyy-mm-dd hh:mi:ss"#;

/// 给模型看的表结构：列、主键、外键、唯一索引，再加默认值、自增和检查约束。
pub(crate) fn ai_context(t: &Table) -> String {
    let mut out = crate::ai::table_text(t, true);
    for c in &t.columns {
        if let Some(d) = &c.default {
            out.push_str(&format!("  DEFAULT {} = {d}\n", c.name));
        }
        if c.auto_increment {
            out.push_str(&format!("  AUTO_INCREMENT {}\n", c.name));
        }
    }
    for ck in &t.checks {
        out.push_str(&format!("  CHECK ({})\n", ck.expression));
    }
    out
}

/// 解析模型给的生成方式：列要存在、方式要认识且参数有效；不能用于该列的（非空列给 NULL、
/// 没有默认值的非空列跳过、模型写的查询）直接丢掉。
pub(crate) fn parse_ai(text: &str, table: &Table) -> Result<Vec<AiFakeColumn>> {
    #[derive(Deserialize)]
    struct Reply {
        columns: Vec<Item>,
    }
    #[derive(Deserialize)]
    struct Item {
        column: String,
        #[serde(rename = "gen")]
        generator: serde_json::Value,
        #[serde(default)]
        reason: String,
    }
    let reply: Reply = serde_json::from_str(crate::ai::json_part(text)?)
        .map_err(|_| Error::internal(msg!("ai.bad_json")))?;
    let mut out: Vec<AiFakeColumn> = Vec::new();
    for item in reply.columns {
        let Some(col) = table.columns.iter().find(|c| c.name.eq_ignore_ascii_case(&item.column)) else {
            continue;
        };
        if out.iter().any(|o| o.name == col.name) {
            continue;
        }
        let Ok(mut g) = serde_json::from_value::<Generator>(item.generator) else { continue };
        if let Generator::Pick { values } = &mut g {
            // 重复的值保留：重复几次就多几倍机会
            values.retain(|v| !v.is_empty());
            values.truncate(AI_PICK_MAX);
        }
        let fits = match &g {
            Generator::Query { .. } | Generator::Reference { .. } => false,
            Generator::Null => col.nullable,
            Generator::Skip => col.nullable || col.default.is_some() || col.auto_increment,
            _ => true,
        };
        if fits && compile(&g).is_ok() {
            out.push(AiFakeColumn {
                name: col.name.clone(),
                generator: g,
                reason: item.reason.trim().to_owned(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datluma_core::ColumnType;
    use datluma_core::schema::PrimaryKey;

    fn col(name: &str, logical: LogicalType) -> Column {
        Column {
            name: name.into(),
            ordinal: 1,
            data_type: ColumnType { native: String::new(), logical },
            nullable: true,
            default: None,
            comment: None,
            auto_increment: false,
            generated: None,
        }
    }

    #[test]
    fn truncates_by_utf8_bytes_for_column_length() {
        assert_eq!(truncate("中文名称".into(), Some(7)), "中文");
        assert_eq!(truncate("abcdef".into(), Some(4)), "abcd");
        assert_eq!(truncate("中文".into(), None), "中文");
    }

    #[test]
    fn suggestions_by_name_and_type() {
        let mut t = Table { name: "t".into(), ..Default::default() };
        t.columns = vec![
            col("id", LogicalType::Int { bits: 32 }),
            col("user_name", LogicalType::VarChar { len: Some(50) }),
            col("email", LogicalType::VarChar { len: Some(100) }),
            col("created_at", LogicalType::Timestamp { tz: false, precision: None }),
            col("pic", LogicalType::Blob),
            col("order_no", LogicalType::VarChar { len: Some(12) }),
        ];
        t.primary_key = Some(PrimaryKey { name: None, columns: vec!["id".into()] });
        let s = suggest(&t, Some(42));
        assert_eq!(s[0].generator, Generator::Sequence { start: 42, step: 1 });
        assert_eq!(s[1].generator, Generator::Name);
        assert_eq!(s[2].generator, Generator::Email);
        assert!(matches!(s[3].generator, Generator::DateTimeRange { .. }));
        assert_eq!(s[4].generator, Generator::Null);
        assert_eq!(s[5].generator, Generator::Regex { pattern: "[A-Z]{2}[0-9]{8}".into() });
    }

    #[test]
    fn oracle_number_key_uses_sequence() {
        // Oracle 的 NUMBER(10) 主键：序列，不是随机小数（100 万行时会撞主键）
        let mut t = Table { name: "T".into(), ..Default::default() };
        t.columns = vec![
            col("ID", LogicalType::Decimal { precision: Some(10), scale: None }),
            col("QTY", LogicalType::Decimal { precision: Some(10), scale: None }),
            col("AMT", LogicalType::Decimal { precision: Some(12), scale: Some(2) }),
            col("X", LogicalType::Decimal { precision: None, scale: None }),
        ];
        t.primary_key = Some(PrimaryKey { name: None, columns: vec!["ID".into()] });
        let s = suggest(&t, None);
        assert_eq!(s[0].generator, Generator::Sequence { start: 1, step: 1 });
        assert!(matches!(s[1].generator, Generator::DecimalRange { scale: 0, .. }), "{:?}", s[1]);
        assert!(matches!(s[2].generator, Generator::DecimalRange { scale: 2, .. }), "{:?}", s[2]);
        assert!(matches!(s[3].generator, Generator::DecimalRange { scale: 2, .. }), "{:?}", s[3]);
    }

    #[test]
    fn parses_ai_suggestions() {
        let mut t = Table { name: "t".into(), ..Default::default() };
        let mut id = col("ID", LogicalType::Int { bits: 32 });
        id.nullable = false;
        let mut code = col("ZT", LogicalType::Char { len: Some(1) });
        code.nullable = false;
        t.columns = vec![id, code, col("BZ", LogicalType::VarChar { len: Some(50) })];
        let text = r#"Here you go:
```json
{"columns":[
 {"column":"id","gen":{"kind":"sequence","start":1,"step":1},"reason":"pk"},
 {"column":"ID","gen":{"kind":"null"}},
 {"column":"ZT","gen":{"kind":"null"},"reason":"bad: not null"},
 {"column":"ZT","gen":{"kind":"pick","values":["0","1","1",""]},"reason":"status"},
 {"column":"BZ","gen":{"kind":"query","sql":"select 1"}},
 {"column":"BZ","gen":{"kind":"int_range","min":9,"max":1}},
 {"column":"BZ","gen":{"kind":"nope"}},
 {"column":"BZ","gen":{"kind":"null"},"reason":" optional "},
 {"column":"XX","gen":{"kind":"bool"}}
]}
```"#;
        let s = parse_ai(text, &t).unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!((s[0].name.as_str(), &s[0].generator), ("ID", &Generator::Sequence { start: 1, step: 1 }));
        assert_eq!(s[1].generator, Generator::Pick { values: vec!["0".into(), "1".into(), "1".into()] });
        assert_eq!((s[2].generator.clone(), s[2].reason.as_str()), (Generator::Null, "optional"));
        assert!(parse_ai("no json", &t).is_err());
        // 提示里的每个例子都要能解析成生成方式
        for line in AI_KINDS.lines().skip(1) {
            for part in line.split("} {") {
                let end = part.rfind('}').map(|i| i + 1).unwrap_or(part.len());
                let json = part[..end].trim();
                let json = if json.starts_with('{') { json.to_owned() } else { format!("{{{json}") };
                let json = if json.ends_with('}') { json } else { format!("{json}}}") };
                let g: Generator = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{json}: {e}"));
                compile(&g).unwrap();
            }
        }
    }

    #[test]
    fn values_respect_ranges_and_lengths() {
        let mut rng = rand::rng();
        let c = col("x", LogicalType::VarChar { len: Some(5) });
        for i in 0..200 {
            let v = generate(&compile(&Generator::IntRange { min: 3, max: 7 }).unwrap(), &c, i, &mut rng)
                .unwrap();
            assert!((3..=7).contains(&v.parse::<i64>().unwrap()));
            let t =
                generate(&compile(&Generator::Text { min_len: 2, max_len: 30 }).unwrap(), &c, i, &mut rng)
                    .unwrap();
            assert!(t.chars().count() <= 5, "{t}");
        }
        let seq = compile(&Generator::Sequence { start: 10, step: 5 }).unwrap();
        assert_eq!(generate(&seq, &c, 3, &mut rng).as_deref(), Some("25"));
        let d = compile(&Generator::DecimalRange { min: 1.0, max: 2.0, scale: 2 }).unwrap();
        let v = generate(&d, &col("d", LogicalType::Decimal { precision: None, scale: None }), 0, &mut rng)
            .unwrap();
        assert_eq!(v.split('.').nth(1).map(str::len), Some(2));
    }

    #[test]
    fn regex_is_limited() {
        let mut rng = rand::rng();
        let c = col("x", LogicalType::Text);
        // `.*` 一类的重复最多 16 次
        let r = compile(&Generator::Regex { pattern: "a.*".into() }).unwrap();
        for i in 0..50 {
            assert!(generate(&r, &c, i, &mut rng).unwrap().chars().count() <= 17);
        }
        let code = compile(&Generator::Regex { pattern: "[A-Z]{2}[0-9]{4}".into() }).unwrap();
        let v = generate(&code, &c, 0, &mut rng).unwrap();
        assert!(v.len() == 6 && v[..2].chars().all(|c| c.is_ascii_uppercase()), "{v}");
        assert!(compile(&Generator::Regex { pattern: "a".repeat(201) }).is_err());
        assert!(compile(&Generator::Regex { pattern: "(".into() }).is_err());
        assert!(compile(&Generator::IntRange { min: 5, max: 1 }).is_err());
    }

    fn fc(name: &str, generator: Generator, null_ratio: u8) -> FakeColumn {
        FakeColumn { name: name.into(), generator, null_ratio }
    }

    #[test]
    fn not_null_columns_must_be_filled() {
        let mut t = Table { name: "t".into(), ..Default::default() };
        let mut a = col("a", LogicalType::Int { bits: 32 });
        a.nullable = false;
        let mut b = col("b", LogicalType::Int { bits: 32 });
        b.nullable = false;
        b.default = Some("0".into());
        t.columns = vec![a, b];
        let ok = |cols: Vec<FakeColumn>| plan(&t, &cols).map(|p| p.len());
        assert!(ok(vec![fc("a", Generator::Null, 0)]).is_err());
        assert!(ok(vec![fc("a", Generator::Skip, 0), fc("b", Generator::Bool, 0)]).is_err());
        assert!(ok(vec![fc("a", Generator::Bool, 30)]).is_err());
        // 有默认值的可以不填
        assert_eq!(ok(vec![fc("a", Generator::Bool, 0), fc("b", Generator::Skip, 0)]).unwrap(), 1);
    }

    #[test]
    fn unique_columns_are_deduplicated_and_nulls_follow_the_ratio() {
        let mut t = Table { name: "t".into(), ..Default::default() };
        t.columns = vec![col("code", LogicalType::VarChar { len: Some(10) }), col("note", LogicalType::Text)];
        t.uniques = vec![datluma_core::schema::UniqueConstraint { name: None, columns: vec!["code".into()] }];
        let cols =
            vec![fc("code", Generator::IntRange { min: 1, max: 50 }, 0), fc("note", Generator::Bool, 50)];
        let mut p = plan(&t, &cols).unwrap();
        let mut rng = rand::rng();
        let (mut codes, mut nulls) = (HashSet::new(), 0);
        for i in 0..300 {
            assert!(codes.insert(p[0].next(i, &mut rng, &[], &[]).unwrap().unwrap()));
            nulls += usize::from(p[1].next(i, &mut rng, &[], &[]).unwrap().is_none());
        }
        assert!((60..240).contains(&nulls), "{nulls}");
        // 列太短，加行号也放不下时报错
        t.columns[0] = col("code", LogicalType::VarChar { len: Some(1) });
        let mut p = plan(&t, &cols[..1]).unwrap();
        let r: Result<Vec<_>> = (0..100).map(|i| p[0].next(i, &mut rng, &[], &[])).collect();
        assert!(r.is_err());
    }

    #[test]
    fn simple_check_constraints_become_choices() {
        assert_eq!(
            check_values("(\"STATUS\" IN ('A', 'B'))", "status"),
            Some(Generator::Pick { values: vec!["A".into(), "B".into()] })
        );
        assert_eq!(check_values("qty BETWEEN 1 AND 9", "qty"), Some(Generator::IntRange { min: 1, max: 9 }));
        assert_eq!(check_values("qty > 0", "qty"), None);
        assert_eq!(check_values("other IN (1)", "qty"), None);
    }

    #[test]
    fn government_columns_are_recognised() {
        let mut t = Table { name: "ry".into(), ..Default::default() };
        t.columns = vec![
            col("SFZH", LogicalType::VarChar { len: Some(18) }),
            col("XB_DM", LogicalType::Char { len: Some(1) }),
            col("MZMC", LogicalType::VarChar { len: Some(20) }),
            col("CSRQ", LogicalType::Char { len: Some(8) }),
            col("TYSHXYDM", LogicalType::VarChar { len: Some(18) }),
            col("SFZH_SHORT", LogicalType::VarChar { len: Some(10) }),
        ];
        let s = suggest(&t, None);
        assert!(matches!(s[0].generator, Generator::IdCard { .. }));
        assert_eq!(s[1].generator, Generator::Gender { name: false });
        assert_eq!(s[2].generator, Generator::Ethnic { name: true });
        assert!(matches!(&s[3].generator, Generator::CharDate { format, .. } if format == "yyyymmdd"));
        assert_eq!(s[4].generator, Generator::CreditCode);
        assert!(!matches!(s[5].generator, Generator::IdCard { .. }), "放不下 18 位");
        let mut rng = rand::rng();
        let d = compile(&s[3].generator).unwrap();
        let v = generate(&d, &t.columns[3], 0, &mut rng).unwrap();
        assert!(v.len() == 8 && v.chars().all(|c| c.is_ascii_digit()), "{v}");
    }
}
