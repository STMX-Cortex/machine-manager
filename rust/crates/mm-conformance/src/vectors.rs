// SPDX-License-Identifier: Apache-2.0
//! The vector files, read as `tests/run_vectors.py` reads them (`load_all`).
//!
//! One file per case, `vectors/<function>/<case>.json`:
//! `{"function", "case", "settings": "base" or absent, "settings_over": {...}, "input": ..., "expected": ...}`.
//! The function is the folder's name (as in the Python runner). The settings of a vector are
//! `vectors/_settings/base.json` (a flat `section.key` map) with `settings_over` applied over it. Folders and files
//! are taken in sorted order; a folder whose name starts with `_` holds no vectors.

use serde_json::{Map, Value};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// One vector case.
#[derive(Debug, Clone)]
pub struct Vector {
    /// The function: the name of the vector's folder.
    pub function: String,
    /// The case: the file name, `.json` included (as the Python runner prints it).
    pub case: String,
    /// The vector's input, as written.
    pub input: Value,
    /// The expected result, as written.
    pub expected: Value,
    /// The flat settings: `base.json` with `settings_over` applied.
    pub settings: Map<String, Value>,
}

impl Vector {
    /// `function/case`, as the Python runner names a vector in its FAIL lines.
    pub fn name(&self) -> String {
        format!("{}/{}", self.function, self.case)
    }
}

/// A vector file that cannot be read: the file and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadError {
    /// The file or folder.
    pub path: PathBuf,
    /// What is wrong with it.
    pub what: String,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "E_VECTOR {}: {}; fix: correct the vector file",
            self.path.display(),
            self.what
        )
    }
}

impl std::error::Error for LoadError {}

/// The repository's `vectors/` folder: env `MM_VECTORS`, else `vectors/` of the checkout this crate is in.
pub fn default_dir() -> PathBuf {
    match std::env::var_os("MM_VECTORS") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../vectors"),
    }
}

fn err(path: &Path, what: impl Into<String>) -> LoadError {
    LoadError {
        path: path.to_path_buf(),
        what: what.into(),
    }
}

fn read_json(path: &Path) -> Result<Value, LoadError> {
    let text = fs::read_to_string(path).map_err(|e| err(path, e.to_string()))?;
    serde_json::from_str(&text).map_err(|e| err(path, format!("not JSON: {e}")))
}

/// The names in a folder, sorted (Python `sorted(os.listdir(...))`).
fn sorted_names(dir: &Path) -> Result<Vec<String>, LoadError> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| err(dir, e.to_string()))? {
        let entry = entry.map_err(|e| err(dir, e.to_string()))?;
        match entry.file_name().into_string() {
            Ok(name) => names.push(name),
            Err(name) => return Err(err(dir, format!("a name that is not UTF-8: {name:?}"))),
        }
    }
    names.sort();
    Ok(names)
}

/// The base settings: `_settings/base.json`, a flat map.
pub fn base_settings(dir: &Path) -> Result<Map<String, Value>, LoadError> {
    let path = dir.join("_settings").join("base.json");
    match read_json(&path)? {
        Value::Object(map) => Ok(map),
        _ => Err(err(&path, "not a JSON object")),
    }
}

/// One vector file with the base settings.
pub fn load_one(
    path: &Path,
    function: &str,
    base: &Map<String, Value>,
) -> Result<Vector, LoadError> {
    let Value::Object(mut doc) = read_json(path)? else {
        return Err(err(path, "not a JSON object"));
    };
    match doc.get("settings") {
        None | Some(Value::Null) => {}
        Some(Value::String(name)) if name == "base" => {}
        Some(other) => {
            return Err(err(
                path,
                format!("settings {other} unknown (only \"base\")"),
            ));
        }
    }
    let mut settings = base.clone();
    match doc.get("settings_over") {
        None | Some(Value::Null) => {}
        Some(Value::Object(over)) => {
            for (k, v) in over {
                settings.insert(k.clone(), v.clone());
            }
        }
        Some(_) => return Err(err(path, "settings_over is not an object")),
    }
    let input = doc.remove("input").ok_or_else(|| err(path, "no input"))?;
    let expected = doc
        .remove("expected")
        .ok_or_else(|| err(path, "no expected"))?;
    let case = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    Ok(Vector {
        function: function.to_string(),
        case,
        input,
        expected,
        settings,
    })
}

/// Every vector under `dir`, sorted by function and case.
pub fn load_all(dir: &Path) -> Result<Vec<Vector>, LoadError> {
    let base = base_settings(dir)?;
    let mut out = Vec::new();
    for function in sorted_names(dir)? {
        let folder = dir.join(&function);
        if function.starts_with('_') || !folder.is_dir() {
            continue;
        }
        for case in sorted_names(&folder)? {
            if case.ends_with(".json") {
                out.push(load_one(&folder.join(&case), &function, &base)?);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let p = std::env::temp_dir()
                .join(format!("mm-conformance-{tag}-{}-{n}", std::process::id()));
            fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
        fn write(&self, rel: &str, v: &Value) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, serde_json::to_string(v).unwrap()).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn settings_over_applies_over_base_and_keeps_its_order() {
        let d = TempDir::new("over");
        d.write(
            "_settings/base.json",
            &json!({"a.x": 1, "a.y": 2, "b.z": 3}),
        );
        d.write("f/one.json", &json!({"function": "f", "case": "one", "settings": "base",
                                       "settings_over": {"a.y": 20, "c.new": true}, "input": {"k": 1}, "expected": 2}));
        d.write(
            "f/two.json",
            &json!({"function": "f", "case": "two", "input": null, "expected": [1.0]}),
        );
        d.write("_skip/three.json", &json!({"input": 1, "expected": 1}));
        fs::write(d.0.join("f/notes.txt"), "not a vector").unwrap();
        let vs = load_all(&d.0).unwrap();
        assert_eq!(vs.len(), 2);
        let one = &vs[0];
        assert_eq!(
            (one.function.as_str(), one.case.as_str(), one.name()),
            ("f", "one.json", "f/one.json".into())
        );
        let keys: Vec<&String> = one.settings.keys().collect();
        assert_eq!(keys, ["a.x", "a.y", "b.z", "c.new"]);
        assert_eq!(one.settings["a.y"], json!(20));
        assert_eq!(one.input, json!({"k": 1}));
        assert_eq!(
            vs[1].settings["a.y"],
            json!(2),
            "each vector has its own copy"
        );
        assert!(vs[1].expected[0].is_f64(), "1.0 stays a float");
    }

    #[test]
    fn sorted_like_python() {
        let d = TempDir::new("sorted");
        d.write("_settings/base.json", &json!({}));
        for (f, c) in [
            ("b", "z.json"),
            ("a", "b.json"),
            ("a", "C.json"),
            ("a", "a-1.json"),
        ] {
            d.write(&format!("{f}/{c}"), &json!({"input": 0, "expected": 0}));
        }
        let names: Vec<String> = load_all(&d.0).unwrap().iter().map(Vector::name).collect();
        assert_eq!(names, ["a/C.json", "a/a-1.json", "a/b.json", "b/z.json"]);
    }

    #[test]
    fn bad_files_are_errors() {
        let d = TempDir::new("bad");
        d.write("_settings/base.json", &json!({}));
        d.write("f/x.json", &json!({"input": 1}));
        let e = load_all(&d.0).unwrap_err();
        assert!(e.to_string().starts_with("E_VECTOR "), "{e}");
        assert!(e.to_string().contains("no expected"), "{e}");
        d.write(
            "f/x.json",
            &json!({"settings": "other", "input": 1, "expected": 1}),
        );
        assert!(load_all(&d.0).unwrap_err().what.contains("unknown"));
        fs::write(d.0.join("f/x.json"), "{not json").unwrap();
        assert!(load_all(&d.0).unwrap_err().what.starts_with("not JSON"));
    }

    #[test]
    fn the_repository_vectors_load() {
        let vs = load_all(&default_dir()).unwrap();
        assert!(vs.len() >= 506, "{} vectors", vs.len());
        assert!(vs.iter().all(|v| v.settings.contains_key("slots.floor")));
    }
}
