use crate::{Error, Result};
use grainy_core::Settings;
use std::sync::{Arc, Mutex};

pub use grainy_core::lut::Lut;

pub fn active(s: &Settings) -> Result<Option<(Arc<Lut>, f32)>> {
    let amount = s.f32("profile_amount").clamp(0., 200.) / 100.;
    if amount == 0. || s.is_none("creative_profile") {
        return Ok(None);
    }
    let invalid = |reason: &str| Error::BadValue { key: "creative_profile".into(), found: reason.into() };
    let record = s.value("creative_profile");
    let cube = if s.str("working_space") == "ProPhoto" {
        record.get("wide_cube").unwrap_or(&record["cube"])
    } else {
        &record["cube"]
    };
    let text = cube.as_str().ok_or_else(|| invalid("missing cube"))?;
    static LAST: Mutex<Option<(String, Arc<Lut>)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, lut)) = last.as_ref().filter(|(source, _)| source == text) {
        return Ok(Some((lut.clone(), amount)));
    }
    let lut = Arc::new(Lut::parse(text).map_err(invalid)?);
    *last = Some((text.to_string(), lut.clone()));
    Ok(Some((lut, amount)))
}
