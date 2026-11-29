//! Camera Raw big-table references in an XMP creative profile.
pub struct Tables {
    pub look: Option<String>,
    pub rgb: Option<String>,
    pub rgb_amount: f32,
}

pub fn tables(xml: &str) -> Result<Tables, String> {
    const CRS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";
    let doc = roxmltree::Document::parse(xml).map_err(|e| e.to_string())?;
    let mut values = std::collections::HashMap::new();
    for n in doc.descendants().filter(|n| n.is_element()) {
        for a in n.attributes().filter(|a| a.namespace() == Some(CRS)) {
            values.insert(a.name(), a.value());
        }
        if n.tag_name().namespace() == Some(CRS) {
            if let Some(text) = n.text() {
                values.insert(n.tag_name().name(), text.trim());
            }
        }
    }
    let table = |key| -> Result<Option<&str>, String> {
        let Some(id) = values.get(key) else { return Ok(None) };
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Invalid {key} digest"));
        }
        values.get(format!("Table_{id}").as_str()).copied().map(Some).ok_or_else(|| format!("Missing table for {key}"))
    };
    let look = table("LookTable")?;
    let rgb = table("RGBTable")?;
    if look.is_none() && rgb.is_none() {
        return Err("No embedded creative look or RGB table".into());
    }
    let rgb_amount = values.get("RGBTableAmount").map_or(Ok(1.0), |s| s.parse::<f32>()).map_err(|e| e.to_string())?;
    if !(0.0..=2.0).contains(&rgb_amount) {
        return Err("Invalid RGB table amount".into());
    }
    Ok(Tables { look: look.map(str::to_owned), rgb: rgb.map(str::to_owned), rgb_amount })
}

/// ACR uses the profile UUID and localized default name to reference an installed look in a sidecar.
pub fn identity(xml: &str) -> Option<(String, String)> {
    const CRS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";
    let doc = roxmltree::Document::parse(xml).ok()?;
    let desc = doc.descendants().find(|node| node.attribute((CRS, "UUID")).is_some())?;
    let uuid = desc.attribute((CRS, "UUID"))?;
    if uuid.len() != 32 || !uuid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let name = desc
        .children()
        .find(|n| n.has_tag_name((CRS, "Name")))?
        .descendants()
        .find(|n| n.attribute(("http://www.w3.org/XML/1998/namespace", "lang")) == Some("x-default"))?
        .text()?;
    Some((name.to_owned(), uuid.to_owned()))
}
