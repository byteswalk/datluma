//! 测试数据生成：按列选生成方式（按列名和类型给出建议），先预览几行，确认后生成到临时 CSV，
//! 交给导入任务按批写入（进度、取消、出错处理都和导入相同）。
//!
//! 正则生成限制复杂度：表达式最长 200 字符，重复次数上限 16，每个值最长 4000 字符（避免 `.*` 一类的
//! 写法生成超长串占满内存）。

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FakeColumn {
    pub name: String,
    #[serde(rename = "gen")]
    pub generator: Generator,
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
}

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

fn truncate(s: String, max: Option<usize>) -> String {
    let max = max.unwrap_or(VALUE_MAX_CHARS).min(VALUE_MAX_CHARS);
    if s.chars().count() <= max { s } else { s.chars().take(max).collect() }
}

/// 第 `i` 行（从 0 起）这一列的值；NULL 为 None。
fn generate(c: &Compiled, col: &Column, i: u64, rng: &mut impl rand::Rng) -> Option<String> {
    let zh = current_lang() == Lang::ZhCn;
    let g = match c {
        Compiled::Skip => return None,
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
        Generator::Phone => {
            if zh {
                CellNumber(ZH_CN).fake_with_rng(rng)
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
        Generator::Regex { .. } => unreachable!("已编译"),
    };
    Some(truncate(s, max_chars(col)))
}

/// 按列名和类型建议的生成方式。`next_key` 是单列整数主键的下一个值（现有最大值加一）。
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
            let generator = match &c.data_type.logical {
                _ if c.generated.is_some() || c.auto_increment => Generator::Skip,
                LogicalType::Int { .. } | LogicalType::UInt { .. } if is_pk => {
                    Generator::Sequence { start: next_key.unwrap_or(1), step: 1 }
                }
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
                LogicalType::Decimal { scale, .. } => Generator::DecimalRange {
                    min: 0.0,
                    max: 10_000.0,
                    scale: scale.unwrap_or(2).clamp(0, 6) as u32,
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
            FakeColumn { name: c.name.clone(), generator }
        })
        .collect()
}

/// 按请求编译各列；返回要写入的列（跳过的不写）。
fn plan<'a>(table: &'a Table, columns: &[FakeColumn]) -> Result<Vec<(&'a Column, Compiled)>> {
    let mut out = Vec::new();
    for fc in columns {
        let col = table
            .columns
            .iter()
            .find(|c| c.name == fc.name)
            .ok_or_else(|| Error::invalid(msg!("fake.unknown_column", name = fc.name)))?;
        let c = compile(&fc.generator)?;
        if !matches!(c, Compiled::Skip) {
            out.push((col, c));
        }
    }
    if out.is_empty() {
        return Err(Error::invalid(msg!("fake.no_columns")));
    }
    Ok(out)
}

impl Service {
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
            if col.is_some_and(|c| {
                matches!(c.data_type.logical, LogicalType::Int { .. } | LogicalType::UInt { .. })
                    && !c.auto_increment
            }) {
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
        let (_, t) =
            self.fake_table(&req.profile_id, req.catalog.as_deref(), &req.schema, &req.table).await?;
        let cols = plan(&t, &req.columns)?;
        let mut rng = rand::rng();
        let rows = (0..PREVIEW_ROWS as u64)
            .map(|i| cols.iter().map(|(col, c)| generate(c, col, i, &mut rng)).collect())
            .collect();
        Ok(FakePreview { columns: cols.iter().map(|(c, _)| c.name.clone()).collect(), rows })
    }

    /// 生成到临时 CSV，再交给导入任务写入。返回任务 id。
    pub async fn start_fake(self: &Arc<Self>, req: FakeRequest) -> Result<String> {
        if req.rows == 0 || req.rows > MAX_ROWS {
            return Err(Error::invalid(msg!("fake.bad_rows", max = MAX_ROWS)));
        }
        let (_, t) =
            self.fake_table(&req.profile_id, req.catalog.as_deref(), &req.schema, &req.table).await?;
        // 先检查一遍（表达式、范围），再进阻塞线程
        let names: Vec<String> = plan(&t, &req.columns)?.iter().map(|(c, _)| c.name.clone()).collect();
        let (id, path) = self.tasks.begin_upload()?;
        let (table, columns, rows) = (t.clone(), req.columns.clone(), req.rows);
        let size = tokio::task::spawn_blocking(move || -> Result<u64> {
            let cols = plan(&table, &columns)?;
            let io = |e: std::io::Error| Error::internal(msg!("export.write_failed", error = e));
            let mut out =
                csv::Writer::from_writer(std::io::BufWriter::new(std::fs::File::create(&path).map_err(io)?));
            let csv_err = |e: csv::Error| Error::internal(msg!("export.write_failed", error = e));
            out.write_record(cols.iter().map(|(c, _)| c.name.as_str())).map_err(csv_err)?;
            let mut rng = rand::rng();
            for i in 0..rows {
                let rec: Vec<String> =
                    cols.iter().map(|(col, c)| generate(c, col, i, &mut rng).unwrap_or_default()).collect();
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
}
