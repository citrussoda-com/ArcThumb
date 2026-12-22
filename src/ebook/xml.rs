//! XML helpers shared by the EPUB and FB2 backends.
//!
//! Both formats use namespace prefixes freely (`opf:item`, `l:href`).
//! We look for a handful of names only, so prefixes are dropped instead
//! of being resolved.

use quick_xml::XmlVersion;
use quick_xml::events::BytesStart;
use quick_xml::name::QName;

/// Strip a namespace prefix (`opf:item` → `item`).
fn strip_namespace(name: &str) -> &str {
    name.split_once(':').map_or(name, |(_, local)| local)
}

/// True if `name` without its namespace prefix equals `expected`. Takes
/// a `QName` so it works for both start and end tags.
pub(super) fn local_name_eq(name: QName, expected: &str) -> bool {
    strip_namespace(name.as_ref()) == expected
}

/// Find the value of an attribute by its name without namespace prefix.
/// Decodes XML character entities, so paths containing `&amp;`
/// round-trip correctly.
pub(super) fn attr_value(e: &BytesStart, key: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|attr| local_name_eq(attr.key, key))?
        .normalized_value(XmlVersion::Implicit1_0)
        .ok()
        .map(|value| value.into_owned())
}
