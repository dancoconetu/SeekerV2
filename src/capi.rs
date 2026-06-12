use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::sync::{LazyLock, Mutex};

use crate::db::Database;
use crate::types::Measure;
use crate::error::Result;

/// Global database handle pool (simple singleton for C API).
static DB: LazyLock<Mutex<Option<Database>>> = LazyLock::new(|| Mutex::new(None));

/// Converts a JSON `Result` into an owned C string, returning the raw pointer.
/// The caller **must** free the returned pointer with `ns_free_string`.
fn result_to_c_string(res: Result<String>) -> *mut c_char {
    match res {
        Ok(json) => CString::new(json).unwrap_or_default().into_raw(),
        Err(e) => CString::new(format!("{{\"error\":\"{}\"}}", e)).unwrap_or_default().into_raw(),
    }
}

/// Opens a database at `path` and holds it in a global singleton.
/// Returns 0 on success, -1 on error.
#[no_mangle]
pub extern "C" fn ns_open(path: *const c_char) -> i32 {
    let c_str = unsafe { CStr::from_ptr(path) };
    let path_str = match c_str.to_str() {
        Ok(s) => s,
        Err(_) => return -1,
    };
    match Database::open(path_str) {
        Ok(db) => {
            *DB.lock().unwrap() = Some(db);
            0
        }
        Err(_) => -1,
    }
}

/// Closes the currently open database.
#[no_mangle]
pub extern "C" fn ns_close() {
    *DB.lock().unwrap() = None;
}

/// Exact search. Returns JSON string (caller must free with `ns_free_string`).
#[no_mangle]
pub extern "C" fn ns_search_exact(name: *const c_char) -> *mut c_char {
    let name_str = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    let db = DB.lock().unwrap();
    let result = match db.as_ref() {
        Some(database) => {
            let searcher = database.search();
            match searcher {
                Ok(s) => {
                    match s.exact(name_str) {
                        Ok(Some(record)) => serde_json::to_string(&record).unwrap_or_else(|_| "{}".to_string()),
                        Ok(None) => "null".to_string(),
                        Err(e) => format!("{{\"error\":\"{}\"}}", e),
                    }
                }
                Err(e) => format!("{{\"error\":\"{}\"}}", e),
            }
        }
        None => "{\"error\":\"no database open\"}".to_string(),
    };
    CString::new(result).unwrap_or_default().into_raw()
}

fn do_fuzzy(db: &Database, query: &str, alpha: f64, measure: &str) -> Result<String> {
    let m = match measure {
        "jaccard" => Measure::Jaccard,
        "dice" => Measure::Dice,
        "overlap" => Measure::Overlap,
        _ => Measure::Cosine,
    };
    let searcher = db.search()?;
    let results = searcher.fuzzy(query, alpha, m)?;
    serde_json::to_string(&results).map_err(|e| crate::error::Error::Serialize(e.to_string()))
}

/// Fuzzy search. Returns JSON array string (caller must free with `ns_free_string`).
#[no_mangle]
pub extern "C" fn ns_search_fuzzy(
    query: *const c_char,
    alpha: f64,
    measure: *const c_char,
) -> *mut c_char {
    let query_str = unsafe { CStr::from_ptr(query) }.to_str().unwrap_or("");
    let measure_str = unsafe { CStr::from_ptr(measure) }.to_str().unwrap_or("cosine");
    let db = DB.lock().unwrap();
    let result = match db.as_ref() {
        Some(database) => result_to_c_string(do_fuzzy(database, query_str, alpha, measure_str)),
        None => CString::new("{\"error\":\"no database open\"}").unwrap().into_raw(),
    };
    result
}

fn do_contains(db: &Database, sub: &str) -> Result<String> {
    let searcher = db.search()?;
    let records = searcher.contains(sub)?;
    serde_json::to_string(&records).map_err(|e| crate::error::Error::Serialize(e.to_string()))
}

/// Contains search. Returns JSON array string (caller must free with `ns_free_string`).
#[no_mangle]
pub extern "C" fn ns_search_contains(substring: *const c_char) -> *mut c_char {
    let sub_str = unsafe { CStr::from_ptr(substring) }.to_str().unwrap_or("");
    let db = DB.lock().unwrap();
    match db.as_ref() {
        Some(database) => result_to_c_string(do_contains(database, sub_str)),
        None => CString::new("{\"error\":\"no database open\"}").unwrap().into_raw(),
    }
}

fn do_in_text(db: &Database, text: &str) -> Result<String> {
    let searcher = db.search()?;
    let records = searcher.in_text(text)?;
    serde_json::to_string(&records).map_err(|e| crate::error::Error::Serialize(e.to_string()))
}

/// In-text search. Returns JSON array string (caller must free with `ns_free_string`).
#[no_mangle]
pub extern "C" fn ns_search_in_text(text: *const c_char) -> *mut c_char {
    let text_str = unsafe { CStr::from_ptr(text) }.to_str().unwrap_or("");
    let db = DB.lock().unwrap();
    match db.as_ref() {
        Some(database) => result_to_c_string(do_in_text(database, text_str)),
        None => CString::new("{\"error\":\"no database open\"}").unwrap().into_raw(),
    }
}

fn do_fuzzy_in_text(db: &Database, text: &str, alpha: f64, measure: &str) -> Result<String> {
    let m = match measure {
        "jaccard" => Measure::Jaccard,
        "dice" => Measure::Dice,
        "overlap" => Measure::Overlap,
        _ => Measure::Cosine,
    };
    let searcher = db.search()?;
    let results = searcher.fuzzy_in_text(text, alpha, m, 3)?;
    serde_json::to_string(&results).map_err(|e| crate::error::Error::Serialize(e.to_string()))
}

/// Fuzzy-in-text search. Returns JSON array string (caller must free with `ns_free_string`).
#[no_mangle]
pub extern "C" fn ns_search_fuzzy_in_text(
    text: *const c_char,
    alpha: f64,
    measure: *const c_char,
) -> *mut c_char {
    let text_str = unsafe { CStr::from_ptr(text) }.to_str().unwrap_or("");
    let measure_str = unsafe { CStr::from_ptr(measure) }.to_str().unwrap_or("cosine");
    let db = DB.lock().unwrap();
    match db.as_ref() {
        Some(database) => result_to_c_string(do_fuzzy_in_text(database, text_str, alpha, measure_str)),
        None => CString::new("{\"error\":\"no database open\"}").unwrap().into_raw(),
    }
}

/// Frees a string returned by any `ns_search_*` or metadata function.
#[no_mangle]
pub extern "C" fn ns_free_string(s: *mut c_char) {
    if !s.is_null() {
        unsafe { drop(CString::from_raw(s)); }
    }
}

// ── Database creation / population API ───────────────────────────────

/// Creates a new (empty) database at `path`. Replaces existing.
/// Returns 0 on success, -1 on error.
#[no_mangle]
pub extern "C" fn ns_create(path: *const c_char) -> i32 {
    let c_str = unsafe { CStr::from_ptr(path) };
    let path_str = match c_str.to_str() {
        Ok(s) => s,
        Err(_) => return -1,
    };
    match Database::create(path_str) {
        Ok(db) => {
            *DB.lock().unwrap() = Some(db);
            0
        }
        Err(_) => -1,
    }
}

/// Adds a batch of entries from a JSON string.
///
/// `json` must be a JSON array of `[name, metadata_or_null]` pairs, e.g.:
/// ```json
/// [["john smith", {"type":"PEP"}], ["jane doe", null]]
/// ```
/// Metadata can be omitted entirely (use `null`).
/// Returns the number of entries added, or -1 on error.
#[no_mangle]
pub extern "C" fn ns_add_batch(json: *const c_char) -> i32 {
    let json_str = match unsafe { CStr::from_ptr(json) }.to_str() {
        Ok(s) => s,
        Err(_) => return -1,
    };
    let pairs: Vec<serde_json::Value> = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => return -1,
    };
    let mut db = DB.lock().unwrap();
    let database = match db.as_mut() {
        Some(d) => d,
        None => return -1,
    };
    for pair in &pairs {
        let name = pair[0].as_str().unwrap_or("");
        let meta = if let Some(arr) = pair.as_array() {
            if arr.len() > 1 && !arr[1].is_null() {
                Some(arr[1].clone())
            } else {
                None
            }
        } else {
            None
        };
        if database.add(name, meta).is_err() {
            return -1;
        }
    }
    pairs.len() as i32
}

/// Persists the current in-memory database to disk.
/// Returns 0 on success, -1 on error.
#[no_mangle]
pub extern "C" fn ns_save() -> i32 {
    let mut db = DB.lock().unwrap();
    match db.as_mut() {
        Some(database) => match database.save() {
            Ok(_) => 0,
            Err(_) => -1,
        },
        None => -1,
    }
}

/// Returns the number of entries in the currently open database.
#[no_mangle]
pub extern "C" fn ns_num_entries() -> u32 {
    DB.lock().unwrap().as_ref().map(|d| d.num_entries()).unwrap_or(0)
}
