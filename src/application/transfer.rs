//! Versioned, escaped TSV task definitions. Not a backup of attempt/history records.
use super::*;
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

const HEADER: &str = "ktask-tasks-v5";
/// v4 rows have no repeat check count; their single-run policy is preserved.
const HEADER_V4: &str = "ktask-tasks-v4";
/// v3 rows have no review lens column (the project's defaults apply); they still import.
const HEADER_V3: &str = "ktask-tasks-v3";
/// v2 rows have no category column (the category is the kind's default); they still import.
const HEADER_V2: &str = "ktask-tasks-v2";
/// v1 rows have no stage limit column; they still import.
const HEADER_V1: &str = "ktask-tasks-v1";
pub(crate) const MAX_BYTES: u64 = 4 * 1024 * 1024;

pub fn encode(definitions: &[Definition]) -> Result<String> {
    let with_check_runs = definitions.iter().any(|d| d.check_runs != 1);
    let mut lines = vec![if with_check_runs { HEADER } else { HEADER_V4 }.to_owned()];
    for d in definitions {
        d.validate()?;
        let mut fields = vec![
            d.kind.as_str().into(),
            d.category.clone().unwrap_or_default(),
            lens_field(d.lenses.as_deref()),
            d.title.clone(),
            d.goal.clone(),
            d.attempt_limit.map_or(String::new(), |n| n.to_string()),
            d.timeout_ms.map_or(String::new(), |n| n.to_string()),
            d.stage_timeout_ms.map_or(String::new(), |n| n.to_string()),
        ];
        if with_check_runs {
            fields.push(d.check_runs.to_string());
        }
        let executor = d.executor.as_ref().map_or_else(
            || std::array::from_fn(|_| String::new()),
            |m| {
                [
                    m.provider.clone(),
                    m.model.clone(),
                    m.effort.clone().unwrap_or_default(),
                ]
            },
        );
        fields.extend(executor);
        // Keep the existing TSV layout for older readers.
        fields.extend((0..9).map(|_| String::new()));
        fields.extend(d.criteria.iter().cloned());
        lines.push(
            fields
                .iter()
                .map(|s| escape(s))
                .collect::<Vec<_>>()
                .join("\t"),
        );
    }
    Ok(lines.join("\n") + "\n")
}
/// The lens column: `default` takes the project's lenses, `none` keeps the ordinary review,
/// otherwise the ordered names (which never contain a comma) joined by commas.
fn lens_field(lenses: Option<&[String]>) -> String {
    match lenses {
        None => "default".into(),
        Some([]) => "none".into(),
        Some(names) => names.join(","),
    }
}
fn lens_names(field: &str) -> Option<Vec<String>> {
    match field {
        "" | "default" => None,
        "none" => Some(Vec::new()),
        names => Some(names.split(',').map(|n| n.trim().to_owned()).collect()),
    }
}
pub fn decode(text: &str) -> Result<Vec<Definition>> {
    let mut lines = text.lines();
    let (stage, with_category, with_lenses, with_check_runs) = match lines.next() {
        Some(HEADER) => (1, true, true, true),
        Some(HEADER_V4) => (1, true, true, false),
        Some(HEADER_V3) => (1, true, false, false),
        Some(HEADER_V2) => (1, false, false, false),
        Some(HEADER_V1) => (0, false, false, false),
        _ => {
            return Err(Error::Conflict(
                "Expected a ktask-tasks TSV export (v1 through v5)".into(),
            ));
        }
    };
    let mut result = Vec::new();
    for line in lines {
        let mut f = line.split('\t').map(unescape).collect::<Result<Vec<_>>>()?;
        // The category and the lenses follow the kind; the rest of the row is the v2 layout.
        let category = if with_category && f.len() > 1 {
            Some(f.remove(1)).filter(|name| !name.is_empty())
        } else {
            None
        };
        let lenses = if with_lenses && f.len() > 1 {
            lens_names(&f.remove(1))
        } else {
            None
        };
        let settings_columns = stage + usize::from(with_check_runs);
        require(
            f.len() >= 18 + settings_columns,
            "Incomplete task definition",
        )?;
        let kind = Kind::parse(&f[0]).ok_or_else(|| Error::Conflict("Unknown task kind".into()))?;
        let offset = 5 + settings_columns;
        let executor = f[offset..offset + 3]
            .iter()
            .any(|s| !s.is_empty())
            .then(|| ModelConfig {
                provider: f[offset].clone(),
                model: f[offset + 1].clone(),
                effort: (!f[offset + 2].is_empty()).then(|| f[offset + 2].clone()),
            });
        let d = Definition {
            title: f[1].clone(),
            goal: f[2].clone(),
            kind,
            category,
            lenses,
            criteria: f[17 + settings_columns..].to_vec(),
            executor,
            attempt_limit: number(&f[3])?,
            timeout_ms: number(&f[4])?,
            stage_timeout_ms: if stage == 1 { number(&f[5])? } else { None },
            check_runs: if with_check_runs {
                f[6].parse()
                    .map_err(|_| Error::Conflict("Invalid check run count".into()))?
            } else {
                1
            },
        };
        d.validate()?;
        result.push(d);
    }
    require(!result.is_empty(), "Import contains no tasks")?;
    Ok(result)
}
fn number(s: &str) -> Result<Option<i64>> {
    if s.is_empty() {
        Ok(None)
    } else {
        s.parse()
            .map(Some)
            .map_err(|_| Error::Conflict("Invalid limit".into()))
    }
}
fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\t', "\\t")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}
fn unescape(s: &str) -> Result<String> {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        out.push(if ch == '\\' {
            match chars.next() {
                Some('\\') => '\\',
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                _ => return Err(Error::Conflict("Invalid TSV escape".into())),
            }
        } else {
            ch
        });
    }
    Ok(out)
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    require(
        fs::metadata(path)?.is_file(),
        "Source must be a regular file",
    )?;
    let file = File::open(path)?;
    require(file.metadata()?.is_file(), "Source must be a regular file")?;
    let mut data = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut data)?;
    require(data.len() as u64 <= MAX_BYTES, "File exceeds 4 MiB limit")?;
    Ok(data)
}
pub fn import(path: &Path) -> Result<Vec<Definition>> {
    let data = read(path)?;
    let text =
        std::str::from_utf8(&data).map_err(|_| Error::Conflict("Import must be UTF-8".into()))?;
    decode(text)
}

pub(crate) fn preview_models(
    paths: &crate::instance::Paths,
    root: &Path,
) -> Result<[Option<ModelConfig>; 4]> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let models = Database::inspect_existing(paths, |db| {
        let Some((project, _)) = Service::project_at(db, &root)? else {
            return Ok(Default::default());
        };
        Ok(profiles::run_defaults(&profiles::resolve_for_preview(
            db, project,
        )?))
    })?;
    Ok(models.unwrap_or_default())
}

pub fn export(path: &Path, data: &str, expected: Option<&[u8]>) -> Result<()> {
    require(
        path.extension().is_some_and(|s| s == "tsv"),
        "Export destination must end in .tsv",
    )?;
    replace(path, data, expected)
}
/// Same-directory atomic replacement; no truncation, no leftover temporary file on failure.
/// An existing destination is replaced only when it still holds `expected`.
pub fn replace(path: &Path, data: &str, expected: Option<&[u8]>) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(data.as_bytes())?;
    temp.as_file().sync_all()?;
    if let Some(expected) = expected {
        let meta = fs::symlink_metadata(path)?;
        require(
            meta.is_file() && !meta.file_type().is_symlink(),
            "Refusing to overwrite a non-regular file",
        )?;
        require(
            read(path)? == expected,
            "Destination changed since confirmation; export again",
        )?;
        temp.persist(path).map_err(|e| Error::Io(e.error))?;
    } else {
        temp.persist_noclobber(path)
            .map_err(|e| Error::Io(e.error))?;
    }
    File::open(parent)?.sync_all()?;
    Ok(())
}
