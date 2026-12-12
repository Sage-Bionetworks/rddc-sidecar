//! Delimited tables: OMOP CDM tables, data dictionaries and other tables.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, BufRead};

use super::{DetectOptions, Detection};
use crate::identifiers;
use crate::model::{FileClass, Flag, IdSystem, Origin};
use crate::omop_cdm;

/// Values kept from the head of a child column for join inference.
pub const CHILD_SAMPLE: usize = 2_000;
/// Distinct values kept from a candidate parent key column.
pub const PARENT_CAP: usize = 200_000;

/// Values sampled from one column, for join inference (spec 5.4).
#[derive(Debug, Clone, Default)]
pub struct ColumnSample {
    pub column: String,
    /// The first non-empty values, up to [`CHILD_SAMPLE`].
    pub head: Vec<String>,
    /// Distinct values, when the column is a candidate key; `None` otherwise.
    pub distinct: Option<HashSet<String>>,
    /// No duplicate seen among the kept values.
    pub unique: bool,
    /// The column had more distinct values than [`PARENT_CAP`].
    pub overflow: bool,
    pub all_integers: bool,
}

/// Lowercase table stem in singular form: `patients` → `patient`.
pub fn singular(stem: &str) -> String {
    let s = stem.to_lowercase();
    if s.len() > 3 && s.ends_with('s') && !s.ends_with("ss") {
        s[..s.len() - 1].to_string()
    } else {
        s
    }
}

pub(super) fn sniff_delimiter(text: &[u8]) -> Option<u8> {
    let lines: Vec<&[u8]> = text.split(|b| *b == b'\n').take(6).filter(|l| !l.is_empty()).collect();
    if lines.len() < 3 {
        return None;
    }
    // The last line may be cut by the head limit; ignore it.
    let lines = &lines[..lines.len() - 1];
    (*b"\t,|;").into_iter().find(|&d| {
        let n = lines[0].iter().filter(|b| **b == d).count();
        n > 0 && lines.iter().all(|l| l.iter().filter(|b| **b == d).count() == n)
    })
}

fn clean(h: &str) -> String {
    h.trim().trim_start_matches('\u{feff}').trim_matches('"').to_string()
}

pub(super) fn detect(
    name: &str,
    stem: &str,
    delim: u8,
    r: &mut dyn BufRead,
    opts: &DetectOptions,
) -> io::Result<Detection> {
    let format = if delim == b'\t' { "text/tab-separated-values" } else { "text/csv" };
    let mut rdr = csv::ReaderBuilder::new().delimiter(delim).flexible(true).has_headers(true).from_reader(r);
    let header: Vec<String> = match rdr.byte_headers() {
        Ok(h) => h.iter().map(|c| clean(&String::from_utf8_lossy(c))).collect(),
        Err(e) => return Err(csv_io(e)),
    };
    let lower: Vec<String> = header.iter().map(|h| h.to_lowercase()).collect();
    let omop = omop_cdm::match_table(&header, stem);
    let dictionary = super::is_dictionary_name(name);
    let own = singular(stem);

    // Which columns to sample for joins (never for OMOP, whose joins the CDM defines).
    let mut parent_cols = BTreeSet::new();
    let mut child_cols = BTreeSet::new();
    if omop.is_none() && !dictionary {
        for (i, c) in lower.iter().enumerate() {
            if c == "id" || *c == format!("{own}_id") {
                parent_cols.insert(i);
            }
            for s in opts.table_stems.iter().filter(|s| **s != own) {
                if c == s || *c == format!("{s}_id") {
                    child_cols.insert(i);
                }
            }
        }
    }
    let mut samples: BTreeMap<usize, ColumnSample> = parent_cols
        .iter()
        .chain(child_cols.iter())
        .map(|&i| {
            let s = ColumnSample {
                column: header[i].clone(),
                distinct: parent_cols.contains(&i).then(HashSet::new),
                unique: true,
                all_integers: true,
                ..Default::default()
            };
            (i, s)
        })
        .collect();

    // Person IDs for OMOP person tables.
    let person = omop.as_ref().is_some_and(|m| m.table == "person");
    let psv = lower.iter().position(|c| c == "person_source_value");
    let pid = lower.iter().position(|c| c == "person_id");
    let mut source_values = BTreeSet::new();
    let mut person_ids = BTreeSet::new();
    let cdm_source = omop.as_ref().is_some_and(|m| m.table == "cdm_source");
    let mut first_row: Option<BTreeMap<String, String>> = None;

    let mut has_value = vec![false; header.len()];
    let mut rows = 0u64;
    let mut rec = csv::ByteRecord::new();
    loop {
        match rdr.read_byte_record(&mut rec) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) if e.is_io_error() => return Err(csv_io(e)),
            Err(_) => {
                rows += 1;
                continue;
            }
        }
        rows += 1;
        for (i, field) in rec.iter().enumerate().take(header.len()) {
            if field.is_empty() {
                continue;
            }
            has_value[i] = true;
            if let Some(s) = samples.get_mut(&i) {
                let v = String::from_utf8_lossy(field).into_owned();
                s.all_integers &= v.bytes().all(|b| b.is_ascii_digit());
                if let Some(d) = s.distinct.as_mut() {
                    if !s.overflow {
                        if d.len() >= PARENT_CAP && !d.contains(&v) {
                            s.overflow = true;
                        } else if !d.insert(v.clone()) {
                            s.unique = false;
                        }
                    }
                }
                if s.head.len() < CHILD_SAMPLE {
                    s.head.push(v);
                }
            }
        }
        if person {
            if let Some(v) = psv.and_then(|i| rec.get(i)).filter(|v| !v.is_empty()) {
                source_values.insert(String::from_utf8_lossy(v).into_owned());
            }
            if let Some(v) = pid.and_then(|i| rec.get(i)).filter(|v| !v.is_empty()) {
                person_ids.insert(String::from_utf8_lossy(v).into_owned());
            }
        }
        if cdm_source && first_row.is_none() {
            first_row = Some(
                lower
                    .iter()
                    .zip(rec.iter())
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(k, v)| (k.clone(), String::from_utf8_lossy(v).trim().to_string()))
                    .collect(),
            );
        }
    }

    let mut det;
    if let Some(m) = &omop {
        det = Detection::new(FileClass::OmopTableFile, format);
        det.cdm_table = Some(m.table.to_string());
        det.cdm_version_hint = m.version_hint;
        if !m.name_matched {
            det.origin("/cdmTable", Origin::Detected, "omop.header_match", Some((m.overlap * 100.0).round() / 100.0));
        }
        if person {
            det.subjects = if !source_values.is_empty() {
                source_values.into_iter().map(|v| (IdSystem::OmopPersonSourceValue, None, v)).collect()
            } else {
                person_ids.into_iter().map(|v| (IdSystem::OmopPersonId, None, v)).collect()
            };
        }
        det.cdm_source_row = first_row;
        det.flags.insert(Flag::ContainsDates);
    } else if dictionary {
        det = Detection::new(FileClass::DocumentationFile, format);
    } else {
        det = Detection::new(FileClass::TabularFile, format);
        det.table_name = Some(stem.to_string());
        det.origin("/tableName", Origin::Detected, "file_stem", Some(0.9));
    }
    det.record_count = Some(rows);
    for (i, h) in header.iter().enumerate() {
        if !has_value[i] {
            continue;
        }
        if let Some(kind) = identifiers::identifier_column(h) {
            det.identifier_columns.push((h.clone(), kind));
        }
        // A dictionary's columns describe other files and hold no subject-level content.
        if dictionary {
            continue;
        }
        if identifiers::is_zip_column(h) {
            det.flags.insert(Flag::ContainsSubStateGeography);
        }
        if identifiers::is_date_column(h) {
            det.flags.insert(Flag::ContainsDates);
        }
        if identifiers::is_free_text_column(h) {
            det.flags.insert(Flag::ContainsFreeText);
        }
    }
    det.columns = header;
    det.join_samples = samples.into_values().filter(|s| !s.head.is_empty()).collect();
    Ok(det)
}

fn csv_io(e: csv::Error) -> io::Error {
    match e.into_kind() {
        csv::ErrorKind::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidData, format!("{other:?}")),
    }
}

/// The header of a delimited table and whether any data row has a value in
/// each column; for the identifier-column scan during validation. Reads at
/// most `max_rows` rows.
pub(crate) fn header_with_values(r: &mut dyn BufRead, delim: u8, max_rows: usize) -> io::Result<Vec<(String, bool)>> {
    let mut rdr = csv::ReaderBuilder::new().delimiter(delim).flexible(true).has_headers(true).from_reader(r);
    let header: Vec<String> =
        rdr.byte_headers().map_err(csv_io)?.iter().map(|c| clean(&String::from_utf8_lossy(c))).collect();
    let mut has = vec![false; header.len()];
    let mut rec = csv::ByteRecord::new();
    for _ in 0..max_rows {
        match rdr.read_byte_record(&mut rec) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) if e.is_io_error() => return Err(csv_io(e)),
            Err(_) => continue,
        }
        for (i, f) in rec.iter().enumerate().take(header.len()) {
            has[i] |= !f.is_empty();
        }
        if has.iter().all(|h| *h) {
            break;
        }
    }
    Ok(header.into_iter().zip(has).collect())
}

/// The delimiter for a declared media type and key.
pub(crate) fn delimiter_for(encoding_format: &str) -> Option<u8> {
    match encoding_format {
        "text/csv" => Some(b','),
        "text/tab-separated-values" => Some(b'\t'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::run;
    use super::*;
    use std::io::Cursor;

    #[test]
    fn omop_person() {
        let cols = omop_cdm::table_columns("person").unwrap().join(",");
        let mut data = format!("{cols}\n");
        data.push_str("1,8532,2012,12,4,,8527,38003564,1,,,src-1,F,0,white,0,nonhispanic,0\n");
        let d = run("omop/person.csv", data.as_bytes());
        assert_eq!(d.class, FileClass::OmopTableFile);
        assert_eq!(d.cdm_table.as_deref(), Some("person"));
        assert_eq!(d.subjects, vec![(IdSystem::OmopPersonSourceValue, None, "src-1".into())]);
        assert_eq!(d.record_count, Some(1));
    }

    #[test]
    fn identifier_columns_need_values() {
        let d = run("t/people.csv", b"Id,SSN,FIRST,ZIP\n1,,Ann,02139\n");
        assert_eq!(d.class, FileClass::TabularFile);
        let cols: Vec<&str> = d.identifier_columns.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(cols, vec!["FIRST"]);
        assert!(d.flags.contains(&Flag::ContainsSubStateGeography));
    }

    #[test]
    fn join_samples() {
        let opts =
            DetectOptions { table_stems: ["patient".to_string(), "visit".to_string()].into(), ..Default::default() };
        let d = crate::detect::detect(
            "r/visits.csv",
            Box::new(Cursor::new(b"id,patient_id,date\nv1,p1,2020\nv2,p1,2021\n".to_vec())),
            &opts,
        )
        .unwrap();
        let cols: Vec<&str> = d.join_samples.iter().map(|s| s.column.as_str()).collect();
        assert_eq!(cols, vec!["id", "patient_id"]);
        assert!(d.join_samples[0].unique);
        assert!(d.join_samples[1].distinct.is_none());
    }

    #[test]
    fn sniffing() {
        assert_eq!(sniff_delimiter(b"a|b|c\n1|2|3\n4|5|6\n"), Some(b'|'));
        assert_eq!(sniff_delimiter(b"Just a sentence, with a comma.\nAnother line here.\n"), None);
    }
}
