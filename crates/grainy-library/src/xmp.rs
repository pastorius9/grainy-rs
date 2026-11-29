//! Port of the sidecar half of `luma/library.py` (`write_sidecar`, `read_sidecar`) with a small ElementTree
//! work-alike, so the bytes written are the bytes Python's `xml.etree.ElementTree` writes.

use crate::pyformat::{parse_int_text, py_str};
use crate::{Error, Result};
use grainy_core::Settings;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const MAX_XML_DEPTH: usize = 128;

/// `library.NS['x']`.
pub const NS_X: &str = "adobe:ns:meta/";
/// `library.NS['rdf']`.
pub const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
/// `library.NS['xmp']`.
pub const NS_XMP: &str = "http://ns.adobe.com/xap/1.0/";
/// `library.NS['dc']`.
pub const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
/// `library.NS['lr']`.
pub const NS_LR: &str = "http://ns.adobe.com/lightroom/1.0/";
/// `library.NS['luma']`.
pub const NS_LUMA: &str = "https://luma.local/ns/1.0/";

const NS_CRS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";

/// The prefixes `ET.register_namespace` knows after `library.py` registered its own (module import order).
const NAMESPACE_MAP: &[(&str, &str)] = &[
    ("http://www.w3.org/XML/1998/namespace", "xml"),
    ("http://www.w3.org/1999/xhtml", "html"),
    ("http://schemas.xmlsoap.org/wsdl/", "wsdl"),
    ("http://www.w3.org/2001/XMLSchema", "xs"),
    ("http://www.w3.org/2001/XMLSchema-instance", "xsi"),
    (NS_X, "x"),
    (NS_RDF, "rdf"),
    (NS_XMP, "xmp"),
    (NS_DC, "dc"),
    (NS_LR, "lr"),
    (NS_LUMA, "luma"),
];

/// An `xml.etree.ElementTree.Element`: the tag and attribute names are in Clark form (`{uri}local`).
#[derive(Clone, Debug, Default)]
pub struct Element {
    /// Tag in Clark notation.
    pub tag: String,
    /// Attributes in document order.
    pub attrib: Vec<(String, String)>,
    /// Text before the first child.
    pub text: Option<String>,
    /// Text after the element.
    pub tail: Option<String>,
    /// Child elements.
    pub children: Vec<Element>,
}

impl Element {
    /// `Element(tag)`.
    pub fn new(tag: &str) -> Self {
        Element { tag: tag.into(), attrib: Vec::new(), text: None, tail: None, children: Vec::new() }
    }
    /// `element.set(key, value)`.
    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        match self.attrib.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => self.attrib.push((key.into(), value)),
        }
    }
    /// `element.get(key)`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.attrib.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    /// `element.iter(tag)`: itself and all descendants with the tag, in document order.
    pub fn iter<'a>(&'a self, tag: &str, out: &mut Vec<&'a Element>) {
        let mut stack = vec![self];
        while let Some(element) = stack.pop() {
            if element.tag == tag {
                out.push(element);
            }
            for child in element.children.iter().rev() {
                stack.push(child);
            }
        }
    }
}

impl Drop for Element {
    fn drop(&mut self) {
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.children);
        }
    }
}

fn clark(namespace: Option<&str>, local: &str) -> String {
    match namespace {
        Some(ns) => format!("{{{ns}}}{local}"),
        None => local.to_owned(),
    }
}

fn start_element(node: roxmltree::Node<'_, '_>) -> Element {
    let name = node.tag_name();
    let mut element = Element::new(&clark(name.namespace(), name.name()));
    for attribute in node.attributes() {
        element.attrib.push((clark(attribute.namespace(), attribute.name()), attribute.value().to_owned()));
    }
    element
}

fn convert(root: roxmltree::Node<'_, '_>) -> Result<Element> {
    let mut stack = vec![(start_element(root), String::new(), root.children())];
    'outer: while let Some(mut frame) = stack.pop() {
        for child in &mut frame.2 {
            if child.is_element() {
                if stack.len() + 1 >= MAX_XML_DEPTH {
                    return Err(Error::Data("XMP 문서의 중첩이 지원 범위를 넘었습니다.".into()));
                }
                flush(&mut frame.1, &mut frame.0);
                stack.push(frame);
                stack.push((start_element(child), String::new(), child.children()));
                continue 'outer;
            } else if child.is_text() {
                frame.1.push_str(child.text().unwrap_or(""));
            }
        }
        flush(&mut frame.1, &mut frame.0);
        if let Some(parent) = stack.last_mut() {
            parent.0.children.push(frame.0);
        } else {
            return Ok(frame.0);
        }
    }
    Err(Error::Data("XMP 문서 구문을 읽지 못했습니다.".into()))
}

fn flush(buffer: &mut String, element: &mut Element) {
    if buffer.is_empty() {
        return;
    }
    let text = std::mem::take(buffer);
    match element.children.last_mut() {
        Some(last) => last.tail = Some(text),
        None => element.text = Some(text),
    }
}

/// `ET.fromstring(text)`: comments and processing instructions are dropped, as the oracle's parser does.
pub fn parse_xml(text: &str) -> Result<Element> {
    let options = roxmltree::ParsingOptions { allow_dtd: false, ..Default::default() };
    let document = roxmltree::Document::parse_with_options(text, options).map_err(|e| Error::Parse(e.to_string()))?;
    convert(document.root_element())
}

fn decode(data: &[u8]) -> Result<String> {
    if data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]) {
        let little = data[0] == 0xff;
        let (chunks, remainder) = data[2..].as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(Error::value("truncated UTF-16 sequence"));
        }
        let units: Vec<u16> = chunks
            .iter()
            .map(|c| if little { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        return String::from_utf16(&units).map_err(|e| Error::value(e.to_string()));
    }
    let body = data.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(data);
    String::from_utf8(body.to_vec()).map_err(|e| Error::value(e.to_string()))
}

fn has_doctype_or_entity(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'!' {
            let mut j = i + 2;
            while j < bytes.len() {
                if let Some(ch) = text[j..].chars().next() {
                    if ch.is_whitespace() {
                        j += ch.len_utf8();
                        continue;
                    }
                }
                break;
            }
            for word in [b"doctype".as_slice(), b"entity".as_slice()] {
                let n = word.len();
                if j + n <= bytes.len() && bytes[j..j + n].eq_ignore_ascii_case(word) {
                    let after = text[j + n..].chars().next();
                    if after.is_none_or(|c| !(c.is_alphanumeric() || c == '_')) {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

/// Port of `adobe_develop.xmp_root`.
pub fn xmp_root(data: &[u8]) -> Result<Element> {
    if data.len() > 16 * 1024 * 1024 {
        return Err(Error::Data("XMP 파일이 지원 크기를 넘었습니다.".into()));
    }
    let text = decode(data)?;
    if has_doctype_or_entity(&text) {
        return Err(Error::Data("외부 정의가 포함된 XMP는 읽지 않습니다.".into()));
    }
    let options = roxmltree::ParsingOptions { allow_dtd: false, ..Default::default() };
    match roxmltree::Document::parse_with_options(&text, options) {
        Ok(document) => convert(document.root_element()),
        Err(_) => Err(Error::Data("XMP 문서 구문을 읽지 못했습니다.".into())),
    }
}

fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

fn escape_cdata(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !is_xml_char(c) {
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_attrib(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !is_xml_char(c) {
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => out.push_str("&#13;"),
            '\n' => out.push_str("&#10;"),
            '\t' => out.push_str("&#09;"),
            _ => out.push(c),
        }
    }
    out
}

struct Names {
    namespaces: Vec<(String, String)>,
    namespace_map: HashMap<String, String>,
    qnames: HashMap<String, String>,
}

impl Names {
    fn add(&mut self, qname: &str) {
        if self.qnames.contains_key(qname) {
            return;
        }
        let value = if let Some(rest) = qname.strip_prefix('{') {
            let (uri, tag) = rest.rsplit_once('}').unwrap_or((rest, ""));
            let mut prefix = self.namespace_map.get(uri).cloned();
            if prefix.is_none() {
                prefix = NAMESPACE_MAP.iter().find(|(u, _)| *u == uri).map(|(_, p)| (*p).to_owned());
                if prefix.is_none() {
                    prefix = Some(format!("ns{}", self.namespaces.len()));
                }
                let chosen = prefix.clone().unwrap_or_default();
                if chosen != "xml" {
                    self.namespaces.push((uri.to_owned(), chosen.clone()));
                }
                self.namespace_map.insert(uri.to_owned(), chosen);
            }
            match prefix {
                Some(p) if !p.is_empty() => format!("{p}:{tag}"),
                _ => tag.to_owned(),
            }
        } else {
            qname.to_owned()
        };
        self.qnames.insert(qname.to_owned(), value);
    }
    fn get<'a>(&'a self, qname: &'a str) -> &'a str {
        self.qnames.get(qname).map(String::as_str).unwrap_or(qname)
    }
}

fn collect_names(root: &Element, names: &mut Names) {
    let mut stack = vec![root];
    while let Some(element) = stack.pop() {
        names.add(&element.tag);
        for (key, _) in &element.attrib {
            names.add(key);
        }
        for child in element.children.iter().rev() {
            stack.push(child);
        }
    }
}

fn write_element(out: &mut String, root: &Element, names: &Names, namespaces: Option<&[(String, String)]>) {
    enum Step<'a> {
        Open(&'a Element, Option<&'a [(String, String)]>),
        Close(&'a Element, &'a str),
    }
    let mut stack = vec![Step::Open(root, namespaces)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Open(element, ns) => {
                let tag = names.get(&element.tag);
                out.push('<');
                out.push_str(tag);
                if !element.attrib.is_empty() || ns.is_some_and(|n| !n.is_empty()) {
                    if let Some(list) = ns {
                        let mut sorted: Vec<&(String, String)> = list.iter().collect();
                        sorted.sort_by(|a, b| a.1.cmp(&b.1));
                        for (uri, prefix) in sorted {
                            let key = if prefix.is_empty() { String::new() } else { format!(":{prefix}") };
                            out.push_str(&format!(" xmlns{key}=\"{}\"", escape_attrib(uri)));
                        }
                    }
                    for (key, value) in &element.attrib {
                        out.push_str(&format!(" {}=\"{}\"", names.get(key), escape_attrib(value)));
                    }
                }
                let text = element.text.as_deref().unwrap_or("");
                if !text.is_empty() || !element.children.is_empty() {
                    out.push('>');
                    out.push_str(&escape_cdata(text));
                    stack.push(Step::Close(element, tag));
                    for child in element.children.iter().rev() {
                        stack.push(Step::Open(child, None));
                    }
                } else {
                    out.push_str(" />");
                    if let Some(tail) = element.tail.as_deref() {
                        out.push_str(&escape_cdata(tail));
                    }
                }
            }
            Step::Close(element, tag) => {
                out.push_str("</");
                out.push_str(tag);
                out.push('>');
                if let Some(tail) = element.tail.as_deref() {
                    out.push_str(&escape_cdata(tail));
                }
            }
        }
    }
}

/// `ET.ElementTree(root).write(path, encoding='utf-8', xml_declaration=True)` as bytes.
pub fn serialize(root: &Element) -> Vec<u8> {
    let mut names = Names { namespaces: Vec::new(), namespace_map: HashMap::new(), qnames: HashMap::new() };
    collect_names(root, &mut names);
    let mut out = String::from("<?xml version='1.0' encoding='utf-8'?>\n");
    write_element(&mut out, root, &names, Some(&names.namespaces));
    out.into_bytes()
}

fn q(namespace: &str, local: &str) -> String {
    format!("{{{namespace}}}{local}")
}

/// Port of `library.write_sidecar`: standard rating, label and keywords plus explicit Grainy settings, written
/// next to (and replacing) the previous sidecar atomically; foreign descriptions in an existing file are kept.
/// `photo` is the catalogue row as `Catalog::photo` returns it (`rating`, `label`, `settings`,
/// `user_metadata`, `keywords`).
pub fn write_sidecar(photo: &Value, path: &Path) -> Result<()> {
    let mut root = if std::fs::symlink_metadata(path).is_ok() {
        let data = sidecar_bytes(path)?;
        if data.len() > 16 * 1024 * 1024 {
            return Err(Error::Parse("XMP sidecar exceeds 16 MiB limit".into()));
        }
        let text = decode(&data)?;
        if has_doctype_or_entity(&text) {
            return Err(Error::Parse("DTD or ENTITY declarations are not allowed in XMP".into()));
        }
        let options = roxmltree::ParsingOptions { allow_dtd: false, ..Default::default() };
        let document =
            roxmltree::Document::parse_with_options(&text, options).map_err(|e| Error::Parse(e.to_string()))?;
        convert(document.root_element())?
    } else {
        Element::new(&q(NS_X, "xmpmeta"))
    };
    let rdf_tag = q(NS_RDF, "RDF");
    let index = match root.children.iter().position(|c| c.tag == rdf_tag) {
        Some(i) => i,
        None => {
            root.children.push(Element::new(&rdf_tag));
            root.children.len() - 1
        }
    };
    let rdf = &mut root.children[index];
    let settings_key = q(NS_LUMA, "Settings");
    // Remove only previous Grainy descriptions to preserve third-party metadata.
    rdf.children.retain(|old| old.get(&settings_key).is_none());
    let mut desc = Element::new(&q(NS_RDF, "Description"));
    let object =
        |key: &str| -> Result<&Value> { photo.get(key).ok_or_else(|| Error::Type(format!("KeyError: '{key}'"))) };
    desc.set(&q(NS_XMP, "Rating"), py_str(object("rating")?));
    desc.set(&q(NS_XMP, "Label"), photo.get("label").map(py_str).unwrap_or_default());
    desc.set(&settings_key, grainy_catalog::json::dumps(object("settings")?, false, false, false));
    let develop = object("settings")?;
    let profile = &develop["creative_profile"];
    if let (Some(name), Some(uuid)) = (profile["name"].as_str(), profile["adobe_uuid"].as_str()) {
        let mut look = Element::new(&q(NS_CRS, "Look"));
        let mut reference = Element::new(&q(NS_RDF, "Description"));
        reference.set(&q(NS_CRS, "Name"), name);
        reference.set(&q(NS_CRS, "UUID"), uuid);
        reference.set(&q(NS_CRS, "Amount"), (develop["profile_amount"].as_f64().unwrap_or(100.) / 100.).to_string());
        reference.set(&q(NS_CRS, "Stubbed"), "true");
        look.children.push(reference);
        desc.children.push(look);
    }
    if let Some(bands) = develop.get("bw_mix").and_then(Value::as_array).filter(|a| a.len() == 8) {
        let enabled = develop["monochrome"].as_bool().unwrap_or(false);
        desc.set(&q(NS_CRS, "ConvertToGrayscale"), if enabled { "True" } else { "False" });
        for (name, band) in ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"].iter().zip(bands)
        {
            desc.set(&q(NS_CRS, &format!("GrayMixer{name}")), py_str(band));
        }
    }
    if let Some(tint) = develop.get("shadows_tint") {
        desc.set(&q(NS_CRS, "ShadowTint"), py_str(tint));
    }
    let empty = json!({});
    desc.set(
        &q(NS_LUMA, "Metadata"),
        grainy_catalog::json::dumps(photo.get("user_metadata").unwrap_or(&empty), false, false, false),
    );
    let keywords: Vec<String> = match object("keywords")? {
        Value::String(text) => text.split(',').map(|k| k.trim().to_owned()).filter(|k| !k.is_empty()).collect(),
        _ => return Err(Error::Type("'keywords' must be a string".into())),
    };
    for (namespace, name) in [(NS_DC, "subject"), (NS_LR, "hierarchicalSubject")] {
        let mut bag = Element::new(&q(NS_RDF, "Bag"));
        for keyword in &keywords {
            let mut item = Element::new(&q(NS_RDF, "li"));
            item.text = Some(keyword.clone());
            bag.children.push(item);
        }
        let mut holder = Element::new(&q(namespace, name));
        holder.children.push(bag);
        desc.children.push(holder);
    }
    rdf.children.push(desc);
    let mut bytes = serialize(&root);
    if cfg!(windows) {
        // `ElementTree.write(filename)` opens the file in text mode: every "\n" becomes "\r\n" on Windows.
        let mut translated = Vec::with_capacity(bytes.len() + 16);
        let mut prev = 0u8;
        for b in bytes {
            if b == b'\n' && prev != b'\r' {
                translated.push(b'\r');
            }
            translated.push(b);
            prev = b;
        }
        bytes = translated;
    }
    use std::io::Write;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| Error::os(&e, path, true))?;
    temporary.write_all(&bytes).map_err(|e| Error::os(&e, path, true))?;
    temporary.as_file().sync_all().map_err(|e| Error::os(&e, path, true))?;
    temporary.persist(path).map_err(|e| Error::os(&e.error, path, false))?;
    Ok(())
}

/// What `library.read_sidecar` returns; a field is `None` when the key is not in the dict.
#[derive(Debug, Default, Clone)]
pub struct Sidecar {
    /// `rating`, clamped to 0..=5.
    pub rating: Option<i64>,
    /// `label`.
    pub label: Option<String>,
    /// `settings`, normalized.
    pub settings: Option<Settings>,
    /// `user_metadata` (any JSON the file carries).
    pub user_metadata: Option<Value>,
    /// `keywords`, comma separated.
    pub keywords: Option<String>,
}

fn sidecar_bytes(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).map_err(|e| Error::os(&e, path, true))?;
    let mut data = Vec::new();
    file.take(16 * 1024 * 1024 + 1).read_to_end(&mut data).map_err(|e| Error::os(&e, path, true))?;
    Ok(data)
}

/// Port of `library.read_sidecar`.
pub fn read_sidecar(path: &Path) -> Result<Sidecar> {
    let root = xmp_root(&sidecar_bytes(path)?)?;
    let mut result = Sidecar::default();
    let mut descriptions = Vec::new();
    root.iter(&q(NS_RDF, "Description"), &mut descriptions);
    for desc in descriptions {
        if let Some(rating) = desc.get(&q(NS_XMP, "Rating")) {
            let n = parse_int_text(rating).ok_or_else(|| {
                Error::value(format!("invalid literal for int() with base 10: {}", crate::pathx::py_repr(rating)))
            })?;
            result.rating = Some(n.clamp(0, 5));
        }
        if let Some(label) = desc.get(&q(NS_XMP, "Label")) {
            result.label = Some(label.to_owned());
        }
        if let Some(edits) = desc.get(&q(NS_LUMA, "Settings")) {
            let value: Value = serde_json::from_str(edits)?;
            if !value.is_object() {
                return Err(Error::Type("'settings' of a sidecar must be an object".into()));
            }
            result.settings = Some(grainy_catalog::settings(&value)?);
        }
        if let Some(meta) = desc.get(&q(NS_LUMA, "Metadata")) {
            result.user_metadata = Some(serde_json::from_str(meta)?);
        }
    }
    let keywords_of = |name: &str| -> Vec<Option<String>> {
        let tag = q(if name == "subject" { NS_DC } else { NS_LR }, name);
        let mut found = Vec::new();
        let mut all = Vec::new();
        let mut stack: Vec<&Element> = root.children.iter().rev().collect();
        while let Some(element) = stack.pop() {
            all.push(element);
            for child in element.children.iter().rev() {
                stack.push(child);
            }
        }
        for holder in all.into_iter().filter(|e| e.tag == tag) {
            for bag in holder.children.iter().filter(|e| e.tag == q(NS_RDF, "Bag")) {
                for item in bag.children.iter().filter(|e| e.tag == q(NS_RDF, "li")) {
                    found.push(item.text.clone());
                }
            }
        }
        found
    };
    let mut keywords = keywords_of("hierarchicalSubject");
    if keywords.is_empty() {
        keywords = keywords_of("subject");
    }
    if !keywords.is_empty() {
        let mut unique: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for text in keywords.into_iter().flatten().filter(|t| !t.is_empty()) {
            if seen.insert(text.clone()) {
                unique.push(text);
            }
        }
        result.keywords = Some(unique.join(", "));
    }
    Ok(result)
}

#[test]
fn oversized_existing_sidecar_is_bounded_before_writing() {
    let file = tempfile::NamedTempFile::new().unwrap();
    file.as_file().set_len(32 * 1024 * 1024).unwrap();
    assert_eq!(sidecar_bytes(file.path()).unwrap().len(), 16 * 1024 * 1024 + 1);
    assert!(write_sidecar(&Value::Null, file.path()).is_err());
    assert_eq!(file.as_file().metadata().unwrap().len(), 32 * 1024 * 1024);
}
