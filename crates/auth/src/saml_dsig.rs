//! SAML 2.0 XML-DSig validation (the `@node-saml/node-saml`
//! `validatePostResponseAsync` equivalent for the oracle config in
//! `js/9router/src/lib/auth/saml.js:88-102`: `wantAssertionsSigned:
//! true`, `acceptedClockSkewMs: 60000`, IdP cert from settings).
//!
//! No XML / XML-DSig crate is available offline (checked `Cargo.lock`
//! and `~/.cargo/registry`), so this module carries a small XML parser
//! plus Exclusive/Inclusive XML Canonicalization (xml-exc-c14n /
//! REC-xml-c14n) sufficient for enveloped signatures — the only shape
//! SAML IdPs emit. Security posture:
//! - DOCTYPE is rejected outright (no DTD, no entities, no XXE).
//! - Exactly one Assertion and exactly one Reference are accepted
//!   (signature-wrapping defense); the profile is read only from the
//!   element whose digest verified.
//! - Verification always uses the configured IdP certificate; an
//!   embedded KeyInfo cert, if present, must match it.
//! - Assertion-level signature preferred; a Response-level signature
//!   covering the assertion is also accepted (both fully verified).
//! - Conditions/Audience/SubjectConfirmationData windows are checked
//!   with the oracle's 60 s clock skew.
//! - Malformed-input bounds: document size, element
//!   nesting depth, and attributes-per-element are capped. The
//!   parser/canonicalizer are recursive, so an uncapped
//!   `<a><a><a>…` document (a few hundred KB) overflowed the stack
//!   and aborted the process instead of returning an error — the
//!   ACS endpoint is unauthenticated, so that was a remote crash.

use std::borrow::Cow;
use std::collections::HashMap;

use serde_json::{Map, Value};
use sha2::Digest as _;

use crate::rsa_keys;

pub const DSIG_NS: &str = "http://www.w3.org/2000/09/xmldsig#";
pub const ASSERTION_NS: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
pub const PROTOCOL_NS: &str = "urn:oasis:names:tc:SAML:2.0:protocol";
pub const XENC_NS: &str = "http://www.w3.org/2001/04/xmlenc#";
pub const XENC11_NS: &str = "http://www.w3.org/2009/xmlenc11#";
const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const INCL_C14N: &str = "http://www.w3.org/TR/2001/REC-xml-c14n-20010315";
/// Largest accepted SAML XML document. Real responses (assertion +
/// attributes + embedded cert) are tens of KB; 8 MiB is generous
/// headroom while bounding parse/canonicalize work per request.
pub const MAX_SAML_XML_BYTES: usize = 8 * 1024 * 1024;
/// Deepest accepted element nesting. Real SAML is ~10 levels.
pub const MAX_SAML_XML_DEPTH: usize = 128;
/// Most attributes accepted on one element (duplicate-attribute
/// detection is O(n^2) without this bound in reach of a flood).
pub const MAX_SAML_XML_ATTRS: usize = 256;
/// Most namespace declarations accepted in one document. Real SAML
/// declares a handful (saml/samlp/ds/xenc, occasionally redeclared
/// per element); an unbounded count let a few hundred KB of unique
/// `xmlns:pN="u"` declarations inflate the in-scope namespace set
/// to tens of thousands of entries that every following sibling
/// then had to clone/scan during parse and canonicalization —
/// allocation amplification on the unauthenticated ACS endpoint.
pub const MAX_SAML_XML_NS_DECLS: usize = 1024;

// ---------------------------------------------------------------------------
// Minimal XML DOM
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct XmlNode {
    pub qname: String,
    pub prefix: String,
    pub local: String,
    pub ns_uri: String,
    /// Non-namespace attributes in document order.
    pub attrs: Vec<XmlAttr>,
    /// `xmlns` / `xmlns:prefix` declarations on this element.
    pub ns_decls: Vec<(String, String)>,
    pub children: Vec<XmlChild>,
}

#[derive(Debug, Clone)]
pub struct XmlAttr {
    pub qname: String,
    pub prefix: String,
    pub local: String,
    pub ns_uri: String,
    pub value: String,
}

#[derive(Debug, Clone)]
pub enum XmlChild {
    Element(XmlNode),
    Text(String),
}

impl XmlNode {
    pub fn attr(&self, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.local == local && a.prefix.is_empty())
            .map(|a| a.value.as_str())
    }

    pub fn child_elements(&self) -> impl Iterator<Item = &XmlNode> {
        self.children.iter().filter_map(|c| match c {
            XmlChild::Element(n) => Some(n),
            XmlChild::Text(_) => None,
        })
    }

    pub fn find_child(&self, ns: &str, local: &str) -> Option<&XmlNode> {
        self.child_elements()
            .find(|n| n.local == local && (ns.is_empty() || n.ns_uri == ns))
    }

    pub fn text_content(&self) -> String {
        let mut out = String::new();
        for c in &self.children {
            match c {
                XmlChild::Text(t) => out.push_str(t),
                XmlChild::Element(n) => out.push_str(&n.text_content()),
            }
        }
        out
    }
}

struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
    ns_decls_total: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }
    fn starts_with(&self, pat: &str) -> bool {
        self.s[self.pos..].starts_with(pat.as_bytes())
    }
    fn expect(&mut self, pat: &str) -> Result<(), String> {
        if self.starts_with(pat) {
            self.pos += pat.len();
            Ok(())
        } else {
            Err(format!("expected {pat:?} at byte {}", self.pos))
        }
    }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }
    fn name(&mut self) -> Result<String, String> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':' | 0x80..=0xff) {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(format!("expected XML name at byte {start}"));
        }
        String::from_utf8(self.s[start..self.pos].to_vec())
            .map_err(|_| "invalid UTF-8 in XML name".to_string())
    }

    /// Decode entity/character references; only the five predefined
    /// entities and numeric references exist without a DTD.
    fn decode_refs(raw: &str) -> Result<String, String> {
        if !raw.contains('&') {
            return Ok(raw.to_string());
        }
        let mut out = String::with_capacity(raw.len());
        let mut rest = raw;
        while let Some(idx) = rest.find('&') {
            out.push_str(&rest[..idx]);
            let semi = rest[idx..]
                .find(';')
                .ok_or("unterminated entity reference")?;
            let ent = &rest[idx + 1..idx + semi];
            match ent {
                "amp" => out.push('&'),
                "lt" => out.push('<'),
                "gt" => out.push('>'),
                "quot" => out.push('"'),
                "apos" => out.push('\''),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    let n = u32::from_str_radix(&ent[2..], 16)
                        .map_err(|_| "invalid character reference")?;
                    out.push(xml_char(n)?);
                }
                _ if ent.starts_with('#') => {
                    let n: u32 = ent[1..]
                        .parse()
                        .map_err(|_| "invalid character reference")?;
                    out.push(xml_char(n)?);
                }
                other => return Err(format!("undefined entity &{other}; (DTD not accepted)")),
            }
            rest = &rest[idx + semi + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    fn parse_document(&mut self) -> Result<XmlNode, String> {
        loop {
            self.skip_ws();
            if self.starts_with("<?") {
                self.skip_pi()?;
            } else if self.starts_with("<!--") {
                self.skip_comment()?;
            } else if self.starts_with("<!DOCTYPE") {
                return Err("DOCTYPE is not accepted in SAML messages".into());
            } else {
                break;
            }
        }
        let root = self.parse_element(&HashMap::new(), 0)?;
        loop {
            self.skip_ws();
            if self.starts_with("<!--") {
                self.skip_comment()?;
            } else if self.starts_with("<?") {
                self.skip_pi()?;
            } else {
                break;
            }
        }
        if self.pos != self.s.len() {
            return Err("trailing content after XML root element".into());
        }
        Ok(root)
    }

    fn skip_pi(&mut self) -> Result<(), String> {
        self.expect("<?")?;
        match self.s[self.pos..].windows(2).position(|w| w == b"?>") {
            Some(i) => {
                self.pos += i + 2;
                Ok(())
            }
            None => Err("unterminated processing instruction".into()),
        }
    }

    fn skip_comment(&mut self) -> Result<(), String> {
        self.expect("<!--")?;
        match self.s[self.pos..].windows(3).position(|w| w == b"-->") {
            Some(i) => {
                self.pos += i + 3;
                Ok(())
            }
            None => Err("unterminated comment".into()),
        }
    }

    fn parse_element(
        &mut self,
        parent_ns: &HashMap<String, String>,
        depth: usize,
    ) -> Result<XmlNode, String> {
        if depth > MAX_SAML_XML_DEPTH {
            return Err(format!(
                "XML nesting deeper than {MAX_SAML_XML_DEPTH} levels is not accepted in SAML messages"
            ));
        }
        self.expect("<")?;
        let qname = self.name()?;
        let (prefix, local) = split_qname(&qname);
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let self_closing = loop {
            self.skip_ws();
            if self.starts_with("/>") {
                self.pos += 2;
                break true;
            }
            if self.peek() == Some(b'>') {
                self.pos += 1;
                break false;
            }
            let aname = self.name()?;
            self.skip_ws();
            self.expect("=")?;
            self.skip_ws();
            let quote = self.peek().ok_or("truncated attribute")?;
            if quote != b'"' && quote != b'\'' {
                return Err("attribute value must be quoted".into());
            }
            self.pos += 1;
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == quote {
                    break;
                }
                if c == b'<' {
                    return Err("'<' in attribute value".into());
                }
                self.pos += 1;
            }
            let raw = std::str::from_utf8(&self.s[start..self.pos])
                .map_err(|_| "invalid UTF-8 in attribute value")?;
            // XML attribute-value normalization (CDATA type): literal
            // tab/newline/CR become space; references are decoded after.
            let normalized: String = raw
                .chars()
                .map(|c| {
                    if matches!(c, '\t' | '\n' | '\r') {
                        ' '
                    } else {
                        c
                    }
                })
                .collect();
            let value = Self::decode_refs(&normalized)?;
            self.expect(std::str::from_utf8(&[quote]).unwrap_or("\""))?;
            if raw_attrs.len() >= MAX_SAML_XML_ATTRS {
                return Err(format!(
                    "more than {MAX_SAML_XML_ATTRS} attributes on one element is not accepted in SAML messages"
                ));
            }
            if raw_attrs.iter().any(|(n, _)| *n == aname) {
                return Err(format!("duplicate attribute {aname}"));
            }
            raw_attrs.push((aname, value));
        };

        // Namespace declarations + in-scope set for this element.
        // The scope map is shared (Cow) when this element declares
        // nothing: cloning it per element made many siblings under
        // a namespace-rich ancestor quadratic in allocations.
        let mut ns_decls: Vec<(String, String)> = Vec::new();
        for (n, v) in &raw_attrs {
            if n == "xmlns" {
                ns_decls.push((String::new(), v.clone()));
            } else if let Some(p) = n.strip_prefix("xmlns:") {
                ns_decls.push((p.to_string(), v.clone()));
            }
        }
        self.ns_decls_total += ns_decls.len();
        if self.ns_decls_total > MAX_SAML_XML_NS_DECLS {
            return Err(format!(
                "more than {MAX_SAML_XML_NS_DECLS} namespace declarations is not accepted in SAML messages"
            ));
        }
        let in_scope: Cow<'_, HashMap<String, String>> = if ns_decls.is_empty() {
            Cow::Borrowed(parent_ns)
        } else {
            let mut scope = parent_ns.clone();
            for (p, uri) in &ns_decls {
                scope.insert(p.clone(), uri.clone());
            }
            Cow::Owned(scope)
        };
        let resolve = |pfx: &str| -> String {
            if pfx == "xml" {
                return "http://www.w3.org/XML/1998/namespace".to_string();
            }
            in_scope.get(pfx).cloned().unwrap_or_default()
        };
        let ns_uri = resolve(&prefix);
        if !prefix.is_empty() && ns_uri.is_empty() {
            return Err(format!("unbound namespace prefix {prefix}"));
        }
        let attrs: Vec<XmlAttr> = raw_attrs
            .into_iter()
            .filter(|(n, _)| n != "xmlns" && !n.starts_with("xmlns:"))
            .map(|(n, v)| {
                let (ap, al) = split_qname(&n);
                let ans = if ap.is_empty() {
                    String::new()
                } else {
                    resolve(&ap)
                };
                XmlAttr {
                    qname: n,
                    prefix: ap,
                    local: al,
                    ns_uri: ans,
                    value: v,
                }
            })
            .collect();

        let mut node = XmlNode {
            qname: qname.clone(),
            prefix,
            local,
            ns_uri,
            attrs,
            ns_decls,
            children: Vec::new(),
        };
        if self_closing {
            return Ok(node);
        }
        loop {
            if self.pos >= self.s.len() {
                return Err(format!("unterminated element <{qname}>"));
            }
            if self.starts_with("</") {
                self.pos += 2;
                let end = self.name()?;
                self.skip_ws();
                self.expect(">")?;
                if end != qname {
                    return Err(format!("mismatched end tag </{end}> for <{qname}>"));
                }
                return Ok(node);
            }
            if self.starts_with("<!--") {
                self.skip_comment()?;
            } else if self.starts_with("<![CDATA[") {
                self.pos += 9;
                let start = self.pos;
                match self.s[self.pos..].windows(3).position(|w| w == b"]]>") {
                    Some(i) => {
                        let text = std::str::from_utf8(&self.s[start..start + i])
                            .map_err(|_| "invalid UTF-8 in CDATA")?
                            .to_string();
                        self.pos += i + 3;
                        node.children.push(XmlChild::Text(text));
                    }
                    None => return Err("unterminated CDATA".into()),
                }
            } else if self.starts_with("<?") {
                self.skip_pi()?;
            } else if self.starts_with("<!") {
                return Err("DOCTYPE/DTD is not accepted in SAML messages".into());
            } else if self.peek() == Some(b'<') {
                let child = self.parse_element(&in_scope, depth + 1)?;
                node.children.push(XmlChild::Element(child));
            } else {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == b'<' {
                        break;
                    }
                    self.pos += 1;
                }
                let raw = std::str::from_utf8(&self.s[start..self.pos])
                    .map_err(|_| "invalid UTF-8 in text")?;
                if raw.contains("]]>") {
                    return Err("']]>' in character data".into());
                }
                node.children.push(XmlChild::Text(Self::decode_refs(raw)?));
            }
        }
    }
}

/// XML 1.0 `Char` production: tab/LF/CR, and everything from 0x20
/// up except the non-characters U+FFFE/U+FFFF (surrogates already
/// fail `char::from_u32`). `&#0;` previously decoded to a NUL byte
/// inside names/attributes, which downstream string handling does
/// not expect from a SAML document.
fn xml_char(n: u32) -> Result<char, String> {
    let c = char::from_u32(n).ok_or("invalid character reference")?;
    if matches!(c, '\t' | '\n' | '\r') || (n >= 0x20 && n != 0xfffe && n != 0xffff) {
        Ok(c)
    } else {
        Err("character reference to a non-XML character".into())
    }
}

fn split_qname(qname: &str) -> (String, String) {
    match qname.split_once(':') {
        Some((p, l)) => (p.to_string(), l.to_string()),
        None => (String::new(), qname.to_string()),
    }
}

/// Parse a SAML XML document (line endings normalized per XML spec).
pub fn parse_xml(xml: &str) -> Result<XmlNode, String> {
    if xml.len() > MAX_SAML_XML_BYTES {
        return Err(format!(
            "SAML XML document larger than {MAX_SAML_XML_BYTES} bytes is not accepted"
        ));
    }
    // Literal control characters (other than tab/LF/CR) are not
    // well-formed XML 1.0 anywhere in the document.
    if xml
        .chars()
        .any(|c| (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err("control character in SAML XML document".into());
    }
    let normalized = xml.replace("\r\n", "\n").replace('\r', "\n");
    let mut p = Parser {
        s: normalized.as_bytes(),
        pos: 0,
        ns_decls_total: 0,
    };
    p.parse_document()
}

// ---------------------------------------------------------------------------
// Canonicalization (exclusive + inclusive, without comments)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum C14nKind {
    Exclusive,
    Inclusive,
}

struct C14nSpec {
    kind: C14nKind,
    inclusive_prefixes: Vec<String>,
}

fn parse_c14n_algorithm(
    alg: &str,
    inclusive_prefix_list: Option<&str>,
) -> Result<C14nSpec, String> {
    let kind = match alg {
        EXC_C14N => C14nKind::Exclusive,
        INCL_C14N => C14nKind::Inclusive,
        other => return Err(format!("unsupported canonicalization algorithm {other}")),
    };
    let inclusive_prefixes = inclusive_prefix_list
        .map(|s| {
            s.split_whitespace()
                .map(|p| {
                    if p == "#default" {
                        String::new()
                    } else {
                        p.to_string()
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(C14nSpec {
        kind,
        inclusive_prefixes,
    })
}

fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(c),
        }
    }
}

fn escape_attr(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#x9;"),
            '\n' => out.push_str("&#xA;"),
            '\r' => out.push_str("&#xD;"),
            _ => out.push(c),
        }
    }
}

/// Canonicalize `node`. `ancestor_ns` is the in-scope namespace set from
/// ancestors *outside* the canonicalized subtree (apex context);
/// `omit` skips one descendant element (the enveloped Signature).
fn canonicalize(
    node: &XmlNode,
    spec: &C14nSpec,
    ancestor_ns: &HashMap<String, String>,
    omit: Option<*const XmlNode>,
) -> Vec<u8> {
    let mut out = String::new();
    c14n_element(
        node,
        spec,
        ancestor_ns,
        &HashMap::new(),
        false,
        omit,
        &mut out,
    );
    out.into_bytes()
}

fn c14n_element(
    node: &XmlNode,
    spec: &C14nSpec,
    in_scope: &HashMap<String, String>,
    rendered: &HashMap<String, String>,
    // Inclusive c14n only: every renderable in-scope prefix was
    // already rendered by an ancestor, so an element that declares
    // nothing new renders no namespace nodes. Without this, each
    // of potentially millions of leaf elements rescanned the whole
    // scope (quadratic in scope size per leaf).
    inclusive_covered: bool,
    omit: Option<*const XmlNode>,
    out: &mut String,
) {
    // In-scope set including this element's declarations, shared
    // (Cow) when this element declares nothing — cloning the scope
    // and rendered sets per element was the same amplification as
    // in the parser, reachable pre-signature-verification via the
    // digest canonicalization of a crafted assertion.
    let scope: Cow<'_, HashMap<String, String>> = if node.ns_decls.is_empty() {
        Cow::Borrowed(in_scope)
    } else {
        let mut scope = in_scope.clone();
        for (p, uri) in &node.ns_decls {
            scope.insert(p.clone(), uri.clone());
        }
        Cow::Owned(scope)
    };
    let lookup = |pfx: &str| -> Option<String> { scope.get(pfx).cloned() };

    // Which namespace nodes to render.
    let mut to_render: Vec<(String, String)> = Vec::new();
    let consider = |pfx: &str, to_render: &mut Vec<(String, String)>| {
        if pfx == "xml" {
            return;
        }
        let uri = lookup(pfx).unwrap_or_default();
        // Skip if an ancestor already rendered the same binding, except
        // the default-namespace undeclaration case (uri empty while an
        // ancestor rendered a non-empty default).
        match rendered.get(pfx) {
            Some(rendered_uri) if *rendered_uri == uri => {}
            None if uri.is_empty() => {}
            _ => {
                if !to_render.iter().any(|(p, _)| p == pfx) {
                    to_render.push((pfx.to_string(), uri));
                }
            }
        }
    };
    match spec.kind {
        C14nKind::Inclusive => {
            if !(inclusive_covered && node.ns_decls.is_empty()) {
                for p in scope.keys() {
                    consider(p, &mut to_render);
                }
            }
        }
        C14nKind::Exclusive => {
            // Visibly utilized: element prefix (or default ns), plus
            // attribute prefixes, plus InclusiveNamespaces list.
            consider(&node.prefix, &mut to_render);
            for a in &node.attrs {
                if !a.prefix.is_empty() {
                    consider(&a.prefix, &mut to_render);
                }
            }
            for p in &spec.inclusive_prefixes {
                consider(p, &mut to_render);
            }
        }
    }
    // Namespace nodes sort lexicographically by prefix (default first).
    to_render.sort_by(|a, b| a.0.cmp(&b.0));

    out.push('<');
    out.push_str(&node.qname);
    for (p, uri) in &to_render {
        if p.is_empty() {
            out.push_str(" xmlns=\"");
        } else {
            out.push_str(&format!(" xmlns:{p}=\""));
        }
        escape_attr(uri, out);
        out.push('"');
    }
    // Attributes sort by (namespace URI, local name); no-namespace first.
    let mut attrs: Vec<&XmlAttr> = node.attrs.iter().collect();
    attrs.sort_by(|a, b| a.ns_uri.cmp(&b.ns_uri).then_with(|| a.local.cmp(&b.local)));
    for a in attrs {
        out.push(' ');
        out.push_str(&a.qname);
        out.push_str("=\"");
        escape_attr(&a.value, out);
        out.push('"');
    }
    out.push('>');

    let child_rendered: Cow<'_, HashMap<String, String>> = if to_render.is_empty() {
        Cow::Borrowed(rendered)
    } else {
        let mut child_rendered = rendered.clone();
        for (p, uri) in &to_render {
            child_rendered.insert(p.clone(), uri.clone());
        }
        Cow::Owned(child_rendered)
    };
    // After an inclusive element, everything renderable from its
    // scope has been rendered; children that declare nothing new
    // inherit that coverage.
    let child_inclusive_covered = spec.kind == C14nKind::Inclusive;
    for child in &node.children {
        match child {
            XmlChild::Text(t) => escape_text(t, out),
            XmlChild::Element(n) => {
                if omit.is_some_and(|o| std::ptr::eq(o, n)) {
                    continue;
                }
                c14n_element(
                    n,
                    spec,
                    &scope,
                    &child_rendered,
                    child_inclusive_covered,
                    omit,
                    out,
                );
            }
        }
    }
    out.push_str(&format!("</{}>", node.qname));
}

// ---------------------------------------------------------------------------
// Signature verification
// ---------------------------------------------------------------------------

fn digest_bytes(alg: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    Ok(match alg {
        "http://www.w3.org/2001/04/xmlenc#sha256" => sha2::Sha256::digest(data).to_vec(),
        "http://www.w3.org/2000/09/xmldsig#sha1" => {
            use sha1::Digest as _;
            sha1::Sha1::digest(data).to_vec()
        }
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => sha2::Sha384::digest(data).to_vec(),
        "http://www.w3.org/2001/04/xmlenc#sha512" => sha2::Sha512::digest(data).to_vec(),
        other => return Err(format!("unsupported digest algorithm {other}")),
    })
}

fn verify_signature_bytes(
    alg: &str,
    key: &rsa::PublicKey,
    data: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    match alg {
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => {
            rsa_keys::verify_sha256(key, data, signature)
        }
        "http://www.w3.org/2000/09/xmldsig#rsa-sha1" => rsa_keys::verify_sha1(key, data, signature),
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha384" => {
            let digest = sha2::Sha384::digest(data);
            key.verify(
                rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha384>(),
                &digest,
                signature,
            )
            .map_err(|e| e.to_string())
        }
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha512" => {
            let digest = sha2::Sha512::digest(data);
            key.verify(
                rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha512>(),
                &digest,
                signature,
            )
            .map_err(|e| e.to_string())
        }
        other => Err(format!("unsupported signature algorithm {other}")),
    }
}

/// In-scope namespaces contributed by `ancestors` (root → parent order).
fn ancestor_scope(ancestors: &[&XmlNode]) -> HashMap<String, String> {
    let mut scope: HashMap<String, String> = HashMap::new();
    for anc in ancestors {
        for (p, uri) in &anc.ns_decls {
            scope.insert(p.clone(), uri.clone());
        }
    }
    scope
}

/// Verify the enveloped `ds:Signature` that is a direct child of
/// `signed` (whose ancestors are `ancestors`) against `idp_key`.
fn verify_enveloped_signature(
    signed: &XmlNode,
    ancestors: &[&XmlNode],
    idp_key: &rsa::PublicKey,
) -> Result<(), String> {
    use rsa::traits::PublicKeyParts as _;
    let signature = signed
        .find_child(DSIG_NS, "Signature")
        .ok_or("element is not signed")?;
    let signed_info = signature
        .find_child(DSIG_NS, "SignedInfo")
        .ok_or("Signature has no SignedInfo")?;
    let c14n_method = signed_info
        .find_child(DSIG_NS, "CanonicalizationMethod")
        .ok_or("SignedInfo has no CanonicalizationMethod")?;
    let incl = c14n_method
        .find_child(EXC_C14N, "InclusiveNamespaces")
        .and_then(|n| n.attr("PrefixList"));
    let spec = parse_c14n_algorithm(c14n_method.attr("Algorithm").unwrap_or(""), incl)?;
    let sig_method = signed_info
        .find_child(DSIG_NS, "SignatureMethod")
        .and_then(|n| n.attr("Algorithm"))
        .unwrap_or("")
        .to_string();

    let references: Vec<&XmlNode> = signed_info
        .child_elements()
        .filter(|n| n.local == "Reference" && n.ns_uri == DSIG_NS)
        .collect();
    if references.len() != 1 {
        return Err(format!(
            "expected exactly one ds:Reference, found {}",
            references.len()
        ));
    }
    let reference = references[0];
    let uri = reference.attr("URI").unwrap_or("");
    let signed_id = signed.attr("ID").unwrap_or("");
    if signed_id.is_empty() || uri != format!("#{signed_id}") {
        return Err("ds:Reference URI does not match the signed element ID".into());
    }

    // Transforms: enveloped-signature + one c14n transform.
    let mut digest_spec: Option<C14nSpec> = None;
    let mut enveloped = false;
    if let Some(transforms) = reference.find_child(DSIG_NS, "Transforms") {
        for t in transforms
            .child_elements()
            .filter(|n| n.local == "Transform" && n.ns_uri == DSIG_NS)
        {
            match t.attr("Algorithm").unwrap_or("") {
                "http://www.w3.org/2000/09/xmldsig#enveloped-signature" => enveloped = true,
                alg @ (EXC_C14N | INCL_C14N) => {
                    let incl = t
                        .find_child(EXC_C14N, "InclusiveNamespaces")
                        .and_then(|n| n.attr("PrefixList"));
                    digest_spec = Some(parse_c14n_algorithm(alg, incl)?);
                }
                other => return Err(format!("unsupported ds:Transform {other}")),
            }
        }
    }
    if !enveloped {
        return Err("ds:Reference lacks the enveloped-signature transform".into());
    }
    let digest_spec = digest_spec.ok_or("ds:Reference lacks a canonicalization transform")?;

    let digest_method = reference
        .find_child(DSIG_NS, "DigestMethod")
        .and_then(|n| n.attr("Algorithm"))
        .unwrap_or("");
    let expected_digest = reference
        .find_child(DSIG_NS, "DigestValue")
        .map(|n| n.text_content())
        .unwrap_or_default();
    let expected_digest =
        rsa_keys::b64_decode_flexible(expected_digest.trim()).ok_or("invalid ds:DigestValue")?;

    let scope = ancestor_scope(ancestors);
    let canonical = canonicalize(
        signed,
        &digest_spec,
        &scope,
        Some(signature as *const XmlNode),
    );
    let actual_digest = digest_bytes(digest_method, &canonical)?;
    if actual_digest != expected_digest {
        return Err("SAML signature digest mismatch (assertion was tampered with)".into());
    }

    // Embedded KeyInfo cert, if present, must be the configured IdP cert.
    if let Some(cert_node) = find_descendant(signature, DSIG_NS, "X509Certificate") {
        let embedded = rsa_keys::rsa_pubkey_from_cert_or_key(cert_node.text_content().trim())
            .map_err(|e| format!("invalid embedded X509Certificate: {e}"))?;
        if embedded.n() != idp_key.n() || embedded.e() != idp_key.e() {
            return Err(
                "embedded X509Certificate does not match the configured IdP certificate".into(),
            );
        }
    }

    let signature_value = signature
        .find_child(DSIG_NS, "SignatureValue")
        .map(|n| n.text_content())
        .unwrap_or_default();
    let signature_bytes =
        rsa_keys::b64_decode_flexible(signature_value.trim()).ok_or("invalid ds:SignatureValue")?;
    // SignedInfo canonicalization sees the Signature element's own
    // declarations plus everything above the signed element.
    let mut si_ancestors: Vec<&XmlNode> = ancestors.to_vec();
    si_ancestors.push(signed);
    si_ancestors.push(signature);
    let si_scope = ancestor_scope(&si_ancestors);
    let si_canonical = canonicalize(signed_info, &spec, &si_scope, None);
    verify_signature_bytes(&sig_method, idp_key, &si_canonical, &signature_bytes)
        .map_err(|_| "SAML signature verification failed".to_string())
}

fn find_descendant<'a>(node: &'a XmlNode, ns: &str, local: &str) -> Option<&'a XmlNode> {
    for child in node.child_elements() {
        if child.local == local && child.ns_uri == ns {
            return Some(child);
        }
        if let Some(found) = find_descendant(child, ns, local) {
            return Some(found);
        }
    }
    None
}

fn collect_assertions<'a>(
    node: &'a XmlNode,
    ancestors: &mut Vec<&'a XmlNode>,
    out: &mut Vec<(Vec<&'a XmlNode>, &'a XmlNode)>,
) {
    // Callers only distinguish 0 / 1 / more-than-1; stop at 2 so a
    // document with millions of Assertion elements does not clone
    // the ancestor chain millions of times before being rejected.
    if out.len() >= 2 {
        return;
    }
    if node.local == "Assertion" && node.ns_uri == ASSERTION_NS {
        out.push((ancestors.clone(), node));
    }
    ancestors.push(node);
    for child in node.child_elements() {
        collect_assertions(child, ancestors, out);
        if out.len() >= 2 {
            break;
        }
    }
    ancestors.pop();
}

/// Parse an xs:dateTime (`2026-12-12T03:00:00Z`, fractional/offset ok)
/// to epoch seconds.
pub fn parse_xs_datetime(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, rest) = s.split_once('T')?;
    // xs:dateTime years may carry a leading '-' (year 0 and before).
    let (year_sign, date) = match date.strip_prefix('-') {
        Some(d) => (-1i64, d),
        None => (1i64, date),
    };
    let mut dparts = date.split('-');
    let year: i64 = year_sign.saturating_mul(dparts.next()?.parse().ok()?);
    let month: i64 = dparts.next()?.parse().ok()?;
    let day: i64 = dparts.next()?.parse().ok()?;
    let (time, offset_secs) = if let Some(t) = rest.strip_suffix('Z') {
        (t, 0i64)
    } else if let Some(idx) = rest.rfind(['+', '-']) {
        if idx == 0 {
            return None;
        }
        let (t, off) = rest.split_at(idx);
        let sign: i64 = if off.starts_with('-') { -1 } else { 1 };
        let mut oparts = off[1..].split(':');
        let oh: i64 = oparts.next()?.parse().ok()?;
        let om: i64 = oparts.next().unwrap_or("0").parse().ok()?;
        (
            t,
            sign.saturating_mul(
                oh.saturating_mul(3600)
                    .saturating_add(om.saturating_mul(60)),
            ),
        )
    } else {
        (rest, 0)
    };
    let time = time.split('.').next()?;
    let mut tparts = time.split(':');
    let h: i64 = tparts.next()?.parse().ok()?;
    let m: i64 = tparts.next()?.parse().ok()?;
    let sec: i64 = tparts.next().unwrap_or("0").parse().ok()?;
    // Days from civil (Howard Hinnant's algorithm). Saturating
    // throughout: absurd field magnitudes (a signed assertion with
    // year 999999999999999999, say) must saturate to a far-future /
    // far-past instant that Conditions checks order correctly, not
    // overflow-panic in debug or wrap to the opposite sign in
    // release and flip an expiry decision.
    let y = if month <= 2 {
        year.saturating_sub(1)
    } else {
        year
    };
    let era = if y >= 0 { y } else { y.saturating_sub(399) } / 400;
    let yoe = y.saturating_sub(era.saturating_mul(400));
    let mp = month.saturating_add(9) % 12;
    let doy = ((153 * mp + 2) / 5).saturating_add(day.saturating_sub(1));
    let doe = yoe
        .saturating_mul(365)
        .saturating_add(yoe / 4)
        .saturating_sub(yoe / 100)
        .saturating_add(doy);
    let days = era
        .saturating_mul(146_097)
        .saturating_add(doe)
        .saturating_sub(719_468);
    Some(
        days.saturating_mul(86_400)
            .saturating_add(h.saturating_mul(3600))
            .saturating_add(m.saturating_mul(60))
            .saturating_add(sec)
            .saturating_sub(offset_secs),
    )
}

pub struct SamlValidationOptions<'a> {
    /// SP entity ID for AudienceRestriction checks (empty = skip).
    pub audience: &'a str,
    /// Expected ACS URL for SubjectConfirmationData Recipient (empty = skip).
    pub recipient: &'a str,
    pub clock_skew_secs: i64,
    /// Injectable clock for tests.
    pub now_epoch_secs: i64,
    /// SP RSA private key PEM for decrypting `EncryptedAssertion`
    /// and `EncryptedID` (XML Encryption key transport). The oracle never configures a
    /// decryption key (`saml.js:88-102` passes the IdP cert as `cert`
    /// and no `privateKey`), so encrypted assertions fail there;
    /// the SP has a real keypair, advertised as an encryption
    /// KeyDescriptor in metadata, so encrypted assertions decrypt.
    /// `None` = encrypted assertions are rejected with a precise error.
    /// SECRET — never logged.
    pub sp_private_key_pem: Option<&'a str>,
}

/// Validate a base64-decoded SAMLResponse XML document against the IdP
/// certificate and return the node-saml-shaped profile
/// (`{ nameID, attributes: {…}, …flattened attributes }`).
pub fn validate_saml_response_xml(
    xml: &str,
    idp_cert: &str,
    opts: &SamlValidationOptions<'_>,
) -> Result<Value, String> {
    let idp_key = rsa_keys::rsa_pubkey_from_cert_or_key(idp_cert)
        .map_err(|e| format!("IdP X.509 Certificate (samlCert) is invalid: {e}"))?;
    let root = parse_xml(xml)?;
    if root.local != "Response" || root.ns_uri != PROTOCOL_NS {
        return Err("SAMLResponse root is not a samlp:Response".into());
    }
    // Status must be Success when present.
    if let Some(status) = root.find_child(PROTOCOL_NS, "Status")
        && let Some(code) = status.find_child(PROTOCOL_NS, "StatusCode")
    {
        let value = code.attr("Value").unwrap_or("");
        if value != "urn:oasis:names:tc:SAML:2.0:status:Success" {
            return Err(format!("SAML response status is not Success: {value}"));
        }
    }
    // EncryptedAssertion (SAML 2.0 §2.3.4 / XML Encryption): decrypt
    // with the SP key, then run the identical signature + conditions
    // checks over the decrypted assertion. A plaintext Assertion next
    // to an EncryptedAssertion is a wrapping attempt — reject.
    let encrypted: Vec<&XmlNode> = root
        .child_elements()
        .filter(|n| n.local == "EncryptedAssertion" && n.ns_uri == ASSERTION_NS)
        .collect();
    if !encrypted.is_empty() {
        if encrypted.len() != 1 {
            return Err(format!(
                "expected exactly one EncryptedAssertion, found {}",
                encrypted.len()
            ));
        }
        let mut plain = Vec::new();
        collect_assertions(&root, &mut Vec::new(), &mut plain);
        if !plain.is_empty() {
            return Err("SAML response carries both Assertion and EncryptedAssertion".into());
        }
        let sp_key_pem = opts
            .sp_private_key_pem
            .ok_or("Encrypted SAML assertion received but no SP decryption key is configured")?;
        let decrypted_xml = decrypt_encrypted_assertion(encrypted[0], sp_key_pem)?;
        let assertion = parse_xml(&decrypted_xml)
            .map_err(|e| format!("decrypted SAML assertion is not valid XML: {e}"))?;
        if assertion.local != "Assertion" || assertion.ns_uri != ASSERTION_NS {
            return Err("decrypted SAML content is not a saml:Assertion".into());
        }
        // The decrypted assertion must itself be signed
        // (wantAssertionsSigned), unless the Response signature covers
        // the EncryptedAssertion element. Verify every signature that
        // is present; require at least one.
        let assertion_signed = assertion.find_child(DSIG_NS, "Signature").is_some();
        let response_signed = root.find_child(DSIG_NS, "Signature").is_some();
        if assertion_signed {
            verify_enveloped_signature(&assertion, &[], &idp_key)?;
        }
        if response_signed {
            verify_enveloped_signature(&root, &[], &idp_key)?;
        }
        if !assertion_signed && !response_signed {
            return Err("SAML assertion is not signed (wantAssertionsSigned)".into());
        }
        check_conditions(&assertion, opts)?;
        return profile_from_assertion(&assertion, Some(sp_key_pem));
    }

    let mut assertions = Vec::new();
    collect_assertions(&root, &mut Vec::new(), &mut assertions);
    if assertions.len() != 1 {
        return Err(if assertions.is_empty() {
            "expected exactly one SAML Assertion, found 0".to_string()
        } else {
            // collect_assertions caps at 2 (see there).
            "expected exactly one SAML Assertion, found at least 2".to_string()
        });
    }
    let (assertion_ancestors, assertion) = &assertions[0];

    // Signature: assertion-level, else response-level covering it.
    let assertion_signed = assertion.find_child(DSIG_NS, "Signature").is_some();
    if assertion_signed {
        verify_enveloped_signature(assertion, assertion_ancestors, &idp_key)?;
    } else if root.find_child(DSIG_NS, "Signature").is_some() {
        verify_enveloped_signature(&root, &[], &idp_key)?;
    } else {
        return Err("SAML assertion is not signed (wantAssertionsSigned)".into());
    }

    check_conditions(assertion, opts)?;
    profile_from_assertion(assertion, opts.sp_private_key_pem)
}

fn check_conditions(assertion: &XmlNode, opts: &SamlValidationOptions<'_>) -> Result<(), String> {
    let now = opts.now_epoch_secs;
    let skew = opts.clock_skew_secs;
    if let Some(conditions) = assertion.find_child(ASSERTION_NS, "Conditions") {
        if let Some(nb) = conditions.attr("NotBefore")
            && let Some(t) = parse_xs_datetime(nb)
            && now.saturating_add(skew) < t
        {
            return Err("SAML assertion is not yet valid (Conditions NotBefore)".into());
        }
        if let Some(noa) = conditions.attr("NotOnOrAfter")
            && let Some(t) = parse_xs_datetime(noa)
            && now.saturating_sub(skew) >= t
        {
            return Err("SAML assertion has expired (Conditions NotOnOrAfter)".into());
        }
        if !opts.audience.is_empty() {
            let audiences: Vec<String> = conditions
                .child_elements()
                .filter(|n| n.local == "AudienceRestriction" && n.ns_uri == ASSERTION_NS)
                .flat_map(|r| {
                    r.child_elements()
                        .filter(|n| n.local == "Audience" && n.ns_uri == ASSERTION_NS)
                        .map(|a| a.text_content().trim().to_string())
                        .collect::<Vec<_>>()
                })
                .collect();
            if !audiences.is_empty() && !audiences.iter().any(|a| a == opts.audience) {
                return Err("SAML assertion audience does not match this SP".into());
            }
        }
    }
    if let Some(subject) = assertion.find_child(ASSERTION_NS, "Subject") {
        for sc in subject
            .child_elements()
            .filter(|n| n.local == "SubjectConfirmation" && n.ns_uri == ASSERTION_NS)
        {
            if let Some(data) = sc.find_child(ASSERTION_NS, "SubjectConfirmationData") {
                if let Some(noa) = data.attr("NotOnOrAfter")
                    && let Some(t) = parse_xs_datetime(noa)
                    && now.saturating_sub(skew) >= t
                {
                    return Err("SAML SubjectConfirmationData has expired".into());
                }
                if !opts.recipient.is_empty()
                    && let Some(recipient) = data.attr("Recipient")
                    && recipient != opts.recipient
                {
                    return Err("SAML SubjectConfirmationData Recipient mismatch".into());
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// EncryptedAssertion decryption (XML Encryption 1.0/1.1)
// ---------------------------------------------------------------------------

fn find_descendant_any_ns<'a>(node: &'a XmlNode, local: &str) -> Option<&'a XmlNode> {
    for child in node.child_elements() {
        if child.local == local && (child.ns_uri == XENC_NS || child.ns_uri == XENC11_NS) {
            return Some(child);
        }
        if let Some(found) = find_descendant_any_ns(child, local) {
            return Some(found);
        }
    }
    None
}

fn cipher_value_b64(node: &XmlNode) -> Result<Vec<u8>, String> {
    // CipherData/CipherValue directly under `node` (EncryptedData or
    // EncryptedKey); a CipherReference is never followed (no external
    // fetches from attacker-controlled XML).
    let cipher_data = node
        .child_elements()
        .find(|n| n.local == "CipherData" && (n.ns_uri == XENC_NS || n.ns_uri == XENC11_NS))
        .ok_or("encrypted element has no CipherData")?;
    if cipher_data
        .child_elements()
        .any(|n| n.local == "CipherReference")
    {
        return Err("CipherReference is not accepted in SAML messages".into());
    }
    let value = cipher_data
        .child_elements()
        .find(|n| n.local == "CipherValue")
        .map(|n| n.text_content())
        .unwrap_or_default();
    rsa_keys::b64_decode_flexible(value.trim()).ok_or_else(|| "invalid CipherValue base64".into())
}

fn encryption_method_algorithm(node: &XmlNode) -> Option<(&XmlNode, String)> {
    let method = node.child_elements().find(|n| {
        n.local == "EncryptionMethod" && (n.ns_uri == XENC_NS || n.ns_uri == XENC11_NS)
    })?;
    Some((method, method.attr("Algorithm").unwrap_or("").to_string()))
}

/// Digest algorithm URI → short name for OAEP.
fn digest_name(uri: &str) -> Option<&'static str> {
    Some(match uri {
        "http://www.w3.org/2000/09/xmldsig#sha1" => "sha1",
        "http://www.w3.org/2001/04/xmlenc#sha256" => "sha256",
        "http://www.w3.org/2001/04/xmldsig-more#sha384" => "sha384",
        "http://www.w3.org/2001/04/xmlenc#sha512" => "sha512",
        _ => return None,
    })
}

/// MGF algorithm URI (XML Encryption 1.1) → MGF1 hash name.
fn mgf_name(uri: &str) -> Option<&'static str> {
    Some(match uri {
        "http://www.w3.org/2009/xmlenc11#mgf1withSHA1" => "sha1",
        "http://www.w3.org/2009/xmlenc11#mgf1withSHA224" => return None,
        "http://www.w3.org/2009/xmlenc11#mgf1withSHA256" => "sha256",
        "http://www.w3.org/2009/xmlenc11#mgf1withSHA384" => "sha384",
        "http://www.w3.org/2009/xmlenc11#mgf1withSHA512" => "sha512",
        _ => return None,
    })
}

fn oaep_decrypt(
    key: &rsa::PrivateKey,
    digest: &str,
    mgf: &str,
    label: Option<&str>,
    ciphertext: &[u8],
) -> Result<Vec<u8>, String> {
    macro_rules! try_oaep {
        ($d:ty, $m:ty) => {
            match label {
                Some(l) => key.decrypt(
                    rsa::Oaep::<$d, $m>::new_with_mgf_hash_and_label(l.as_bytes().to_vec()),
                    ciphertext,
                ),
                None => key.decrypt(rsa::Oaep::<$d, $m>::new_with_mgf_hash(), ciphertext),
            }
        };
    }
    let result = match (digest, mgf) {
        ("sha1", "sha1") => try_oaep!(sha1::Sha1, sha1::Sha1),
        ("sha1", "sha256") => try_oaep!(sha1::Sha1, rsa::sha2::Sha256),
        ("sha256", "sha1") => try_oaep!(rsa::sha2::Sha256, sha1::Sha1),
        ("sha256", "sha256") => try_oaep!(rsa::sha2::Sha256, rsa::sha2::Sha256),
        ("sha384", "sha1") => try_oaep!(rsa::sha2::Sha384, sha1::Sha1),
        ("sha384", "sha384") => try_oaep!(rsa::sha2::Sha384, rsa::sha2::Sha384),
        ("sha512", "sha1") => try_oaep!(rsa::sha2::Sha512, sha1::Sha1),
        ("sha512", "sha512") => try_oaep!(rsa::sha2::Sha512, rsa::sha2::Sha512),
        _ => {
            return Err(format!(
                "unsupported OAEP digest/MGF combination {digest}/{mgf}"
            ));
        }
    };
    result.map_err(|_| "RSA-OAEP key transport decryption failed".to_string())
}

/// Decrypt the session key carried by `xenc:EncryptedKey` with the
/// SP private key. Two placements occur in the wild and both are
/// accepted: inside `EncryptedData/ds:KeyInfo` (most IdPs) and as a
/// sibling of `EncryptedData` under the `EncryptedAssertion` /
/// `EncryptedID` wrapper (the SAML `EncryptedElementType` sequence).
fn decrypt_session_key(
    encrypted_data: &XmlNode,
    wrapper: &XmlNode,
    sp_key: &rsa::PrivateKey,
) -> Result<Vec<u8>, String> {
    let encrypted_key = find_descendant_any_ns(encrypted_data, "EncryptedKey")
        .or_else(|| {
            wrapper.child_elements().find(|n| {
                n.local == "EncryptedKey" && (n.ns_uri == XENC_NS || n.ns_uri == XENC11_NS)
            })
        })
        .ok_or("encrypted element has no EncryptedKey (key transport)")?;
    let (method, algorithm) =
        encryption_method_algorithm(encrypted_key).ok_or("EncryptedKey has no EncryptionMethod")?;
    let ciphertext = cipher_value_b64(encrypted_key)?;
    match algorithm.as_str() {
        // RSAES-PKCS1-v1_5 (legacy IdPs; Bleichenbacher note: errors
        // are collapsed to one message and no oracle is exposed — the
        // ACS response is a redirect either way).
        "http://www.w3.org/2001/04/xmlenc#rsa-1_5" => sp_key
            .decrypt(rsa::Pkcs1v15Encrypt, &ciphertext)
            .map_err(|_| "RSA-1.5 key transport decryption failed".to_string()),
        // RSA-OAEP: xmlenc#rsa-oaep-mgf1p defaults to SHA-1/MGF1-SHA1
        // with optional ds:DigestMethod; xmlenc11#rsa-oaep carries
        // explicit DigestMethod + MGF children.
        "http://www.w3.org/2001/04/xmlenc#rsa-oaep-mgf1p"
        | "http://www.w3.org/2009/xmlenc11#rsa-oaep" => {
            let digest = method
                .child_elements()
                .find(|n| n.local == "DigestMethod")
                .and_then(|n| n.attr("Algorithm"))
                .map(|uri| {
                    digest_name(uri).ok_or_else(|| format!("unsupported OAEP DigestMethod {uri}"))
                })
                .transpose()?
                .unwrap_or("sha1");
            let mgf = method
                .child_elements()
                .find(|n| n.local == "MGF")
                .and_then(|n| n.attr("Algorithm"))
                .map(|uri| mgf_name(uri).ok_or_else(|| format!("unsupported OAEP MGF {uri}")))
                .transpose()?
                .unwrap_or(if algorithm.ends_with("rsa-oaep") {
                    digest
                } else {
                    "sha1"
                });
            let label = method
                .child_elements()
                .find(|n| n.local == "OAEPparams")
                .map(|n| {
                    let raw = rsa_keys::b64_decode_flexible(n.text_content().trim())
                        .ok_or("invalid OAEPparams base64")?;
                    String::from_utf8(raw)
                        .map_err(|_| "non-UTF-8 OAEPparams label is not supported".to_string())
                })
                .transpose()?;
            oaep_decrypt(sp_key, digest, mgf, label.as_deref(), &ciphertext)
        }
        other => Err(format!("unsupported SAML key transport algorithm {other}")),
    }
}

fn aes_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use aes::cipher::{BlockDecrypt as _, KeyInit as _, generic_array::GenericArray};
    if iv.len() != 16 || ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err("AES-CBC ciphertext is malformed".into());
    }
    let mut blocks: Vec<GenericArray<u8, aes::cipher::typenum::U16>> = ciphertext
        .as_chunks::<16>()
        .0
        .iter()
        .map(|c| *GenericArray::from_slice(c))
        .collect();
    match key.len() {
        16 => aes::Aes128::new_from_slice(key)
            .map_err(|_| "bad AES key")?
            .decrypt_blocks(&mut blocks),
        24 => aes::Aes192::new_from_slice(key)
            .map_err(|_| "bad AES key")?
            .decrypt_blocks(&mut blocks),
        32 => aes::Aes256::new_from_slice(key)
            .map_err(|_| "bad AES key")?
            .decrypt_blocks(&mut blocks),
        _ => return Err(format!("unsupported AES key length {}", key.len())),
    }
    let mut plain = Vec::with_capacity(ciphertext.len());
    let mut prev: &[u8] = iv;
    for (i, block) in blocks.iter().enumerate() {
        for j in 0..16 {
            plain.push(block[j] ^ prev[j]);
        }
        prev = &ciphertext[i * 16..(i + 1) * 16];
    }
    xmlenc_unpad(plain, 16, "AES-CBC")
}

/// XML Encryption padding (REC-xmlenc-core §5.2): the last byte is
/// the pad length (1..=block size, a full block when the plaintext
/// is block-aligned) and the preceding pad bytes are arbitrary —
/// *not* necessarily PKCS#7-uniform, though PKCS#7 output (what most
/// IdPs emit) is a valid subset. Only the length byte is checked.
fn xmlenc_unpad(mut plain: Vec<u8>, block_len: usize, label: &str) -> Result<Vec<u8>, String> {
    let pad = *plain
        .last()
        .ok_or_else(|| format!("{label} plaintext empty"))? as usize;
    if pad == 0 || pad > block_len || pad > plain.len() {
        return Err(format!("{label} padding check failed"));
    }
    plain.truncate(plain.len() - pad);
    Ok(plain)
}

/// 3DES-EDE-CBC decrypt (`xmlenc#tripledes-cbc`, legacy IdPs):
/// 24-byte key, 8-byte IV prepended to the CipherValue by the
/// caller, XML-Enc padding. Cipher is `crate::des3` (pure Rust,
/// FIPS known-answer tested) since no `des` crate is available
/// offline.
fn triple_des_cbc_decrypt(key: &[u8], iv: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let key: &[u8; 24] = key
        .try_into()
        .map_err(|_| "3DES key must be 24 bytes".to_string())?;
    if iv.len() != 8 || ciphertext.is_empty() || !ciphertext.len().is_multiple_of(8) {
        return Err("3DES-CBC ciphertext is malformed".into());
    }
    let mut plain = Vec::with_capacity(ciphertext.len());
    let mut prev: &[u8] = iv;
    for chunk in ciphertext.as_chunks::<8>().0 {
        let block = crate::des3::triple_des_decrypt_block(key, chunk);
        plain.extend(block.iter().zip(prev).map(|(a, b)| a ^ b));
        prev = chunk;
    }
    xmlenc_unpad(plain, 8, "3DES-CBC")
}

fn aes_gcm_decrypt(key: &[u8], iv: &[u8], ciphertext_and_tag: &[u8]) -> Result<Vec<u8>, String> {
    use aes_gcm::aead::{Aead as _, KeyInit as _};
    // XML Encryption 1.1 GCM: IV is prepended to CipherValue; the
    // 128-bit tag trails the ciphertext (aes-gcm crate layout).
    match key.len() {
        16 => aes_gcm::Aes128Gcm::new_from_slice(key)
            .map_err(|_| "bad AES-GCM key")?
            .decrypt(aes_gcm::Nonce::from_slice(iv), ciphertext_and_tag),
        32 => aes_gcm::Aes256Gcm::new_from_slice(key)
            .map_err(|_| "bad AES-GCM key")?
            .decrypt(aes_gcm::Nonce::from_slice(iv), ciphertext_and_tag),
        _ => return Err(format!("unsupported AES-GCM key length {}", key.len())),
    }
    .map_err(|_| "AES-GCM decryption/authentication failed".to_string())
}

/// Decrypt the `xenc:EncryptedData` inside an encrypted-element
/// wrapper (`EncryptedAssertion`, `EncryptedID`, …) to the plaintext
/// XML. Supports AES-128/192/256-CBC, AES-128/256-GCM and legacy
/// 3DES-CBC data encryption with RSA-1.5 / RSA-OAEP
/// (SHA-1/256/384/512) key transport — the combinations node-saml's
/// xml-encryption stack and mainstream IdPs (Okta, Entra ID,
/// Shibboleth, Keycloak) emit.
fn decrypt_encrypted_element(
    wrapper: &XmlNode,
    sp_private_key_pem: &str,
) -> Result<String, String> {
    let encrypted_data = wrapper
        .child_elements()
        .find(|n| n.local == "EncryptedData" && (n.ns_uri == XENC_NS || n.ns_uri == XENC11_NS))
        .ok_or("encrypted element has no xenc:EncryptedData")?;
    let (_, algorithm) = encryption_method_algorithm(encrypted_data)
        .ok_or("EncryptedData has no EncryptionMethod")?;
    let sp_key = rsa_keys::parse_private_key_pem(sp_private_key_pem)
        .map_err(|e| format!("SP decryption key is invalid: {e}"))?;
    let session_key = decrypt_session_key(encrypted_data, wrapper, &sp_key)?;
    let cipher = cipher_value_b64(encrypted_data)?;
    let plain = match algorithm.as_str() {
        "http://www.w3.org/2001/04/xmlenc#aes128-cbc"
        | "http://www.w3.org/2001/04/xmlenc#aes192-cbc"
        | "http://www.w3.org/2001/04/xmlenc#aes256-cbc"
        | "http://www.w3.org/2009/xmlenc11#aes128-cbc"
        | "http://www.w3.org/2009/xmlenc11#aes192-cbc"
        | "http://www.w3.org/2009/xmlenc11#aes256-cbc" => {
            let expected = if algorithm.contains("aes128") {
                16
            } else if algorithm.contains("aes192") {
                24
            } else {
                32
            };
            if session_key.len() != expected {
                return Err(format!(
                    "decrypted session key length {} does not match {algorithm}",
                    session_key.len()
                ));
            }
            if cipher.len() < 32 {
                return Err("AES-CBC CipherValue too short".into());
            }
            aes_cbc_decrypt(&session_key, &cipher[..16], &cipher[16..])?
        }
        "http://www.w3.org/2009/xmlenc11#aes128-gcm"
        | "http://www.w3.org/2009/xmlenc11#aes256-gcm" => {
            let expected = if algorithm.contains("aes128") { 16 } else { 32 };
            if session_key.len() != expected {
                return Err(format!(
                    "decrypted session key length {} does not match {algorithm}",
                    session_key.len()
                ));
            }
            if cipher.len() < 12 + 16 {
                return Err("AES-GCM CipherValue too short".into());
            }
            aes_gcm_decrypt(&session_key, &cipher[..12], &cipher[12..])?
        }
        // Legacy 3DES-EDE-CBC (XML Encryption 1.0): 24-byte session
        // key, 8-byte IV prepended to the CipherValue.
        "http://www.w3.org/2001/04/xmlenc#tripledes-cbc" => {
            if session_key.len() != 24 {
                return Err(format!(
                    "decrypted session key length {} does not match {algorithm}",
                    session_key.len()
                ));
            }
            if cipher.len() < 16 {
                return Err("3DES-CBC CipherValue too short".into());
            }
            triple_des_cbc_decrypt(&session_key, &cipher[..8], &cipher[8..])?
        }
        other => {
            return Err(format!(
                "unsupported SAML data encryption algorithm {other}"
            ));
        }
    };
    String::from_utf8(plain).map_err(|_| "decrypted SAML content is not valid UTF-8".to_string())
}

/// Decrypt a `saml:EncryptedAssertion` element to the assertion XML.
pub fn decrypt_encrypted_assertion(
    encrypted_assertion: &XmlNode,
    sp_private_key_pem: &str,
) -> Result<String, String> {
    decrypt_encrypted_element(encrypted_assertion, sp_private_key_pem)
}

/// A decrypted `saml:NameID` (from `saml:EncryptedID`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptedNameId {
    pub name_id: String,
    pub format: Option<String>,
    pub name_qualifier: Option<String>,
    pub sp_name_qualifier: Option<String>,
}

/// Decrypt a `saml:EncryptedID` (a.k.a. EncryptedNameID) element —
/// the encrypted subject identifier some IdPs emit instead of a
/// plaintext `saml:NameID` — and extract the NameID value + Format.
pub fn decrypt_encrypted_name_id(
    encrypted_id: &XmlNode,
    sp_private_key_pem: &str,
) -> Result<DecryptedNameId, String> {
    let decrypted_xml = decrypt_encrypted_element(encrypted_id, sp_private_key_pem)?;
    let name_id_node = parse_xml(&decrypted_xml)
        .map_err(|e| format!("decrypted SAML NameID is not valid XML: {e}"))?;
    if name_id_node.local != "NameID" || name_id_node.ns_uri != ASSERTION_NS {
        return Err("decrypted SAML content is not a saml:NameID".into());
    }
    let name_id = name_id_node.text_content().trim().to_string();
    if name_id.is_empty() {
        return Err("decrypted SAML NameID is empty".into());
    }
    Ok(DecryptedNameId {
        name_id,
        format: name_id_node.attr("Format").map(str::to_string),
        name_qualifier: name_id_node.attr("NameQualifier").map(str::to_string),
        sp_name_qualifier: name_id_node.attr("SPNameQualifier").map(str::to_string),
    })
}

fn profile_from_assertion(
    assertion: &XmlNode,
    sp_private_key_pem: Option<&str>,
) -> Result<Value, String> {
    let mut profile = Map::new();
    let subject = assertion.find_child(ASSERTION_NS, "Subject");
    let plain_name_id = subject.and_then(|s| s.find_child(ASSERTION_NS, "NameID"));
    // EncryptedID (SAML 2.0 §2.3.4; some stacks call the element
    // EncryptedNameID) carries the NameID under XML Encryption
    // instead of in plaintext. Exactly one of the two forms may be
    // present — both together is a wrapping attempt.
    let encrypted_ids: Vec<&XmlNode> = subject
        .map(|s| {
            s.child_elements()
                .filter(|n| {
                    (n.local == "EncryptedID" || n.local == "EncryptedNameID")
                        && n.ns_uri == ASSERTION_NS
                })
                .collect()
        })
        .unwrap_or_default();
    if encrypted_ids.len() > 1 {
        return Err(format!(
            "expected at most one EncryptedID, found {}",
            encrypted_ids.len()
        ));
    }
    if plain_name_id.is_some() && !encrypted_ids.is_empty() {
        return Err("SAML Subject carries both NameID and EncryptedID".into());
    }
    let (name_id, name_id_format) = if let Some(encrypted_id) = encrypted_ids.first() {
        let sp_key_pem = sp_private_key_pem
            .ok_or("Encrypted SAML NameID received but no SP decryption key is configured")?;
        let decrypted = decrypt_encrypted_name_id(encrypted_id, sp_key_pem)?;
        (decrypted.name_id, decrypted.format)
    } else if let Some(node) = plain_name_id {
        (
            node.text_content().trim().to_string(),
            node.attr("Format").map(str::to_string),
        )
    } else {
        (String::new(), None)
    };
    if !name_id.is_empty() {
        profile.insert("nameID".into(), Value::String(name_id));
        if let Some(format) = name_id_format.filter(|f| !f.is_empty()) {
            profile.insert("nameIDFormat".into(), Value::String(format));
        }
    }
    let mut attributes = Map::new();
    if let Some(stmt) = assertion.find_child(ASSERTION_NS, "AttributeStatement") {
        for attr in stmt
            .child_elements()
            .filter(|n| n.local == "Attribute" && n.ns_uri == ASSERTION_NS)
        {
            let Some(name) = attr.attr("Name") else {
                continue;
            };
            let values: Vec<Value> = attr
                .child_elements()
                .filter(|n| n.local == "AttributeValue" && n.ns_uri == ASSERTION_NS)
                .map(|v| Value::String(v.text_content()))
                .collect();
            if values.is_empty() {
                continue;
            }
            // node-saml flattens single values onto the profile and
            // keeps the full map under `attributes`.
            let flat = if values.len() == 1 {
                values[0].clone()
            } else {
                Value::Array(values.clone())
            };
            profile.entry(name.to_string()).or_insert(flat);
            attributes.insert(name.to_string(), Value::Array(values));
        }
    }
    profile.insert("attributes".into(), Value::Object(attributes));
    Ok(Value::Object(profile))
}

/// Build a signed SAMLResponse for tests: assertion signed enveloped
/// with exclusive c14n + rsa-sha256, embedded cert in KeyInfo. This is
/// the test IdP; production code only verifies.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn sign_saml_response_for_test(
    assertion_xml_unsigned: &str,
    response_attrs: &str,
    key: &rsa::PrivateKey,
    cert_pem: &str,
) -> Result<String, String> {
    // Sign the assertion subtree standalone, then wrap in Response.
    // The assertion element must declare the SAML namespaces itself so
    // canonicalization inside the Response matches standalone.
    let assertion = parse_xml(assertion_xml_unsigned)?;
    let assertion_id = assertion.attr("ID").unwrap_or("_assertion").to_string();
    let digest_spec = parse_c14n_algorithm(EXC_C14N, None)?;
    let canonical = canonicalize(&assertion, &digest_spec, &HashMap::new(), None);
    let digest = sha2::Sha256::digest(&canonical);
    let signed_info = format!(
        "<ds:SignedInfo xmlns:ds=\"{DSIG_NS}\">\
         <ds:CanonicalizationMethod Algorithm=\"{EXC_C14N}\"/>\
         <ds:SignatureMethod Algorithm=\"http://www.w3.org/2001/04/xmldsig-more#rsa-sha256\"/>\
         <ds:Reference URI=\"#{assertion_id}\"><ds:Transforms>\
         <ds:Transform Algorithm=\"http://www.w3.org/2000/09/xmldsig#enveloped-signature\"/>\
         <ds:Transform Algorithm=\"{EXC_C14N}\"/></ds:Transforms>\
         <ds:DigestMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>\
         <ds:DigestValue>{}</ds:DigestValue></ds:Reference></ds:SignedInfo>",
        rsa_keys::b64url_padded(&digest)
            .replace('-', "+")
            .replace('_', "/")
    );
    let si_node = parse_xml(&signed_info)?;
    let si_canonical = canonicalize(&si_node, &digest_spec, &HashMap::new(), None);
    let signature = rsa_keys::sign_sha256(key, &si_canonical)?;
    let sig_b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&signature)
    };
    let signature_xml = format!(
        "<ds:Signature xmlns:ds=\"{DSIG_NS}\">{signed_info}\
         <ds:SignatureValue>{sig_b64}</ds:SignatureValue>\
         <ds:KeyInfo><ds:X509Data><ds:X509Certificate>{}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></ds:Signature>",
        rsa_keys::cert_pem_body(cert_pem)
    );
    // Insert Signature right after the Issuer element (schema order),
    // else as first child. The digest was computed without it, which
    // is exactly the enveloped transform.
    let signed_assertion = insert_after_issuer(assertion_xml_unsigned, &signature_xml);
    Ok(format!(
        "<samlp:Response xmlns:samlp=\"{PROTOCOL_NS}\" xmlns:saml=\"{ASSERTION_NS}\" {response_attrs}>\
         <samlp:Status><samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/></samlp:Status>\
         {signed_assertion}</samlp:Response>"
    ))
}

/// Encrypt a (signed) assertion XML into a `saml:EncryptedAssertion`
/// for tests — the test IdP side of [`decrypt_encrypted_assertion`].
/// `variant` is one of `aes256-cbc+rsa-oaep-sha256`,
/// `aes128-cbc+rsa-1_5`, `aes256-gcm+rsa-oaep-sha1`,
/// `tripledes-cbc+rsa-oaep-sha256`, `tripledes-cbc+rsa-1_5`, any of
/// which may carry a `+sibling-key` suffix to place the
/// `EncryptedKey` next to `EncryptedData` instead of inside
/// `ds:KeyInfo`. Session key/IV are fixed test bytes; never use
/// outside tests.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn encrypt_saml_assertion_for_test(
    assertion_xml: &str,
    sp_public_key: &rsa::PublicKey,
    variant: &str,
) -> Result<String, String> {
    encrypt_saml_element_for_test(assertion_xml, sp_public_key, variant, "EncryptedAssertion")
}

/// Encrypt a `saml:NameID` XML into a `saml:EncryptedID` for tests —
/// the test IdP side of [`decrypt_encrypted_name_id`]. Same variants
/// as [`encrypt_saml_assertion_for_test`].
#[cfg(any(test, feature = "test-fixtures"))]
pub fn encrypt_saml_name_id_for_test(
    name_id_xml: &str,
    sp_public_key: &rsa::PublicKey,
    variant: &str,
) -> Result<String, String> {
    encrypt_saml_element_for_test(name_id_xml, sp_public_key, variant, "EncryptedID")
}

#[cfg(any(test, feature = "test-fixtures"))]
fn encrypt_saml_element_for_test(
    assertion_xml: &str,
    sp_public_key: &rsa::PublicKey,
    variant: &str,
    wrapper: &str,
) -> Result<String, String> {
    let sibling_key = variant.ends_with("+sibling-key");
    let variant = variant.strip_suffix("+sibling-key").unwrap_or(variant);
    use base64::Engine as _;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let mut rng = getrandom::SysRng;
    let (data_alg, key_transport_xml, cipher_value) = match variant {
        "aes256-cbc+rsa-oaep-sha256"
        | "aes128-cbc+rsa-1_5"
        | "tripledes-cbc+rsa-oaep-sha256"
        | "tripledes-cbc+rsa-1_5" => {
            let is_3des = variant.starts_with("tripledes");
            let key_len = if is_3des {
                24
            } else if variant.starts_with("aes256") {
                32
            } else {
                16
            };
            let block_len = if is_3des { 8 } else { 16 };
            let session_key: Vec<u8> = (0..key_len).map(|i| 0xA0 + i as u8).collect();
            let iv: Vec<u8> = vec![0x11; block_len];
            // XML-Enc pad + CBC encrypt. The 3DES path deliberately
            // uses non-uniform pad bytes (only the last byte is the
            // length) to prove the decryptor follows REC-xmlenc-core
            // §5.2 rather than PKCS#7; AES keeps PKCS#7-uniform.
            let mut plain = assertion_xml.as_bytes().to_vec();
            let pad = block_len - (plain.len() % block_len);
            if is_3des {
                plain.extend(std::iter::repeat_n(0xABu8, pad - 1));
                plain.push(pad as u8);
            } else {
                plain.extend(std::iter::repeat_n(pad as u8, pad));
            }
            use aes::cipher::{BlockEncrypt as _, KeyInit as _, generic_array::GenericArray};
            let mut out = iv.clone();
            let mut prev = iv;
            for chunk in plain.chunks_exact(block_len) {
                let mut block: Vec<u8> = chunk.iter().zip(&prev).map(|(a, b)| a ^ b).collect();
                if is_3des {
                    let key: &[u8; 24] = session_key.as_slice().try_into().map_err(|_| "key")?;
                    let input: &[u8; 8] = block.as_slice().try_into().map_err(|_| "block")?;
                    block = crate::des3::triple_des_encrypt_block(key, input).to_vec();
                } else {
                    let ga = GenericArray::from_mut_slice(&mut block);
                    if key_len == 32 {
                        aes::Aes256::new_from_slice(&session_key)
                            .map_err(|_| "key")?
                            .encrypt_block(ga);
                    } else {
                        aes::Aes128::new_from_slice(&session_key)
                            .map_err(|_| "key")?
                            .encrypt_block(ga);
                    }
                }
                prev = block.clone();
                out.extend_from_slice(&block);
            }
            let (transport_alg, encrypted_key) = if variant.contains("oaep-sha256") {
                (
                    format!(
                        "<xenc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#rsa-oaep-mgf1p\">\
                         <ds:DigestMethod xmlns:ds=\"{DSIG_NS}\" Algorithm=\"http://www.w3.org/2001/04/xmlenc#sha256\"/>\
                         </xenc:EncryptionMethod>"
                    ),
                    sp_public_key
                        .encrypt(
                            &mut rng,
                            rsa::Oaep::<rsa::sha2::Sha256, sha1::Sha1>::new_with_mgf_hash(),
                            &session_key,
                        )
                        .map_err(|e| e.to_string())?,
                )
            } else {
                (
                    "<xenc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#rsa-1_5\"/>"
                        .to_string(),
                    sp_public_key
                        .encrypt(&mut rng, rsa::Pkcs1v15Encrypt, &session_key)
                        .map_err(|e| e.to_string())?,
                )
            };
            let data_alg = if is_3des {
                "http://www.w3.org/2001/04/xmlenc#tripledes-cbc"
            } else if key_len == 32 {
                "http://www.w3.org/2001/04/xmlenc#aes256-cbc"
            } else {
                "http://www.w3.org/2001/04/xmlenc#aes128-cbc"
            };
            (data_alg, (transport_alg, encrypted_key), out)
        }
        "aes256-gcm+rsa-oaep-sha1" => {
            let session_key: Vec<u8> = (0..32).map(|i| 0xB0 + i as u8).collect();
            let iv: [u8; 12] = [0x22; 12];
            use aes_gcm::aead::{Aead as _, KeyInit as _};
            let ct = aes_gcm::Aes256Gcm::new_from_slice(&session_key)
                .map_err(|_| "key")?
                .encrypt(aes_gcm::Nonce::from_slice(&iv), assertion_xml.as_bytes())
                .map_err(|_| "gcm encrypt")?;
            let mut out = iv.to_vec();
            out.extend_from_slice(&ct);
            let encrypted_key = sp_public_key
                .encrypt(&mut rng, rsa::Oaep::<sha1::Sha1>::new(), &session_key)
                .map_err(|e| e.to_string())?;
            (
                "http://www.w3.org/2009/xmlenc11#aes256-gcm",
                (
                    "<xenc:EncryptionMethod Algorithm=\"http://www.w3.org/2001/04/xmlenc#rsa-oaep-mgf1p\"/>"
                        .to_string(),
                    encrypted_key,
                ),
                out,
            )
        }
        other => return Err(format!("unknown test encryption variant {other}")),
    };
    let (transport_xml, encrypted_key) = key_transport_xml;
    let encrypted_key_xml = format!(
        "<xenc:EncryptedKey>{transport_xml}\
         <xenc:CipherData><xenc:CipherValue>{}</xenc:CipherValue></xenc:CipherData>\
         </xenc:EncryptedKey>",
        b64(&encrypted_key)
    );
    let (key_info_xml, sibling_xml) = if sibling_key {
        // Outside EncryptedData the xenc prefix needs its own decl.
        (
            String::new(),
            encrypted_key_xml.replacen(
                "<xenc:EncryptedKey>",
                &format!("<xenc:EncryptedKey xmlns:xenc=\"{XENC_NS}\">"),
                1,
            ),
        )
    } else {
        (
            format!("<ds:KeyInfo xmlns:ds=\"{DSIG_NS}\">{encrypted_key_xml}</ds:KeyInfo>"),
            String::new(),
        )
    };
    Ok(format!(
        "<saml:{wrapper} xmlns:saml=\"{ASSERTION_NS}\">\
         <xenc:EncryptedData xmlns:xenc=\"{XENC_NS}\" Type=\"http://www.w3.org/2001/04/xmlenc#Element\">\
         <xenc:EncryptionMethod Algorithm=\"{data_alg}\"/>{key_info_xml}\
         <xenc:CipherData><xenc:CipherValue>{}</xenc:CipherValue></xenc:CipherData>\
         </xenc:EncryptedData>{sibling_xml}</saml:{wrapper}>",
        b64(&cipher_value)
    ))
}

#[cfg(any(test, feature = "test-fixtures"))]
fn insert_after_issuer(assertion_xml: &str, signature_xml: &str) -> String {
    if let Some(idx) = assertion_xml.find("</saml:Issuer>") {
        let at = idx + "</saml:Issuer>".len();
        return format!(
            "{}{}{}",
            &assertion_xml[..at],
            signature_xml,
            &assertion_xml[at..]
        );
    }
    match assertion_xml.find('>') {
        Some(idx) => format!(
            "{}{}{}",
            &assertion_xml[..=idx],
            signature_xml,
            &assertion_xml[idx + 1..]
        ),
        None => assertion_xml.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_idp() -> (rsa::PrivateKey, String) {
        let key = rsa_keys::generate_rsa2048().unwrap();
        let cert = rsa_keys::generate_self_signed_cert_pem(&key, "test-idp").unwrap();
        (key, cert)
    }

    fn assertion(not_on_or_after: &str) -> String {
        format!(
            "<saml:Assertion xmlns:saml=\"{ASSERTION_NS}\" ID=\"_a1\" Version=\"2.0\" IssueInstant=\"2026-12-12T03:00:00Z\">\
             <saml:Issuer>https://idp.example.com</saml:Issuer>\
             <saml:Subject><saml:NameID Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\">user@example.com</saml:NameID>\
             <saml:SubjectConfirmation Method=\"urn:oasis:names:tc:SAML:2.0:cm:bearer\">\
             <saml:SubjectConfirmationData NotOnOrAfter=\"{not_on_or_after}\" Recipient=\"https://sp.example.com/api/auth/saml/acs\" InResponseTo=\"_req1\"/>\
             </saml:SubjectConfirmation></saml:Subject>\
             <saml:Conditions NotBefore=\"2026-12-12T02:59:00Z\" NotOnOrAfter=\"{not_on_or_after}\">\
             <saml:AudienceRestriction><saml:Audience>urn:9router:sp</saml:Audience></saml:AudienceRestriction></saml:Conditions>\
             <saml:AttributeStatement>\
             <saml:Attribute Name=\"email\"><saml:AttributeValue>user@example.com</saml:AttributeValue></saml:Attribute>\
             <saml:Attribute Name=\"displayName\"><saml:AttributeValue>Test User</saml:AttributeValue></saml:Attribute>\
             </saml:AttributeStatement></saml:Assertion>"
        )
    }

    fn opts(now: i64) -> SamlValidationOptions<'static> {
        SamlValidationOptions {
            audience: "urn:9router:sp",
            recipient: "https://sp.example.com/api/auth/saml/acs",
            clock_skew_secs: 60,
            now_epoch_secs: now,
            sp_private_key_pem: None,
        }
    }

    #[test]
    fn signed_assertion_validates_and_yields_profile() {
        let (key, cert) = test_idp();
        let xml = sign_saml_response_for_test(
            &assertion("2026-12-12T03:05:00Z"),
            "ID=\"_r1\" Version=\"2.0\" InResponseTo=\"_req1\"",
            &key,
            &cert,
        )
        .unwrap();
        let now = parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();
        let profile = validate_saml_response_xml(&xml, &cert, &opts(now)).unwrap();
        assert_eq!(profile["nameID"], "user@example.com");
        assert_eq!(profile["email"], "user@example.com");
        assert_eq!(profile["displayName"], "Test User");
    }

    #[test]
    fn tampered_assertion_fails_digest() {
        let (key, cert) = test_idp();
        let xml = sign_saml_response_for_test(
            &assertion("2026-12-12T03:05:00Z"),
            "ID=\"_r1\"",
            &key,
            &cert,
        )
        .unwrap();
        let tampered = xml.replace("user@example.com", "attacker@example.com");
        let now = parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();
        let err = validate_saml_response_xml(&tampered, &cert, &opts(now)).unwrap_err();
        assert!(err.contains("digest"), "{err}");
    }

    #[test]
    fn wrong_idp_cert_and_expired_and_unsigned_rejected() {
        let (key, cert) = test_idp();
        let (_other_key, other_cert) = test_idp();
        let xml = sign_saml_response_for_test(
            &assertion("2026-12-12T03:05:00Z"),
            "ID=\"_r1\"",
            &key,
            &cert,
        )
        .unwrap();
        let now = parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();
        assert!(validate_saml_response_xml(&xml, &other_cert, &opts(now)).is_err());
        let later = parse_xs_datetime("2026-12-12T04:00:00Z").unwrap();
        let err = validate_saml_response_xml(&xml, &cert, &opts(later)).unwrap_err();
        assert!(err.contains("expired"), "{err}");
        // Unsigned assertion.
        let unsigned = format!(
            "<samlp:Response xmlns:samlp=\"{PROTOCOL_NS}\" xmlns:saml=\"{ASSERTION_NS}\" ID=\"_r1\">{}</samlp:Response>",
            assertion("2026-12-12T03:05:00Z")
        );
        let err = validate_saml_response_xml(&unsigned, &cert, &opts(now)).unwrap_err();
        assert!(err.contains("not signed"), "{err}");
    }

    #[test]
    fn encrypted_assertion_decrypts_and_validates_all_variants() {
        let (idp_key, idp_cert) = test_idp();
        let sp_key = rsa_keys::generate_rsa2048().unwrap();
        let sp_pem = rsa_keys::private_key_pkcs1_pem(&sp_key).unwrap();
        let sp_pub = rsa::PublicKey::from(&sp_key);
        // Sign first (IdPs sign, then encrypt), extract the assertion.
        let signed = sign_saml_response_for_test(
            &assertion("2026-12-12T03:05:00Z"),
            "ID=\"_r1\"",
            &idp_key,
            &idp_cert,
        )
        .unwrap();
        let start = signed.find("<saml:Assertion").unwrap();
        let end = signed.rfind("</samlp:Response>").unwrap();
        let signed_assertion = &signed[start..end];
        let now = parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();
        for variant in [
            "aes256-cbc+rsa-oaep-sha256",
            "aes128-cbc+rsa-1_5",
            "aes256-gcm+rsa-oaep-sha1",
            "tripledes-cbc+rsa-oaep-sha256",
            "tripledes-cbc+rsa-1_5+sibling-key",
        ] {
            let encrypted =
                encrypt_saml_assertion_for_test(signed_assertion, &sp_pub, variant).unwrap();
            let xml = format!(
                "<samlp:Response xmlns:samlp=\"{PROTOCOL_NS}\" xmlns:saml=\"{ASSERTION_NS}\" ID=\"_r1\">\
                 <samlp:Status><samlp:StatusCode Value=\"urn:oasis:names:tc:SAML:2.0:status:Success\"/></samlp:Status>\
                 {encrypted}</samlp:Response>"
            );
            let mut o = opts(now);
            o.sp_private_key_pem = Some(&sp_pem);
            let profile = validate_saml_response_xml(&xml, &idp_cert, &o)
                .unwrap_or_else(|e| panic!("{variant}: {e}"));
            assert_eq!(profile["nameID"], "user@example.com", "{variant}");
            assert_eq!(profile["email"], "user@example.com", "{variant}");
            // Without the SP key: precise error, never a profile.
            let err = validate_saml_response_xml(&xml, &idp_cert, &opts(now)).unwrap_err();
            assert!(err.contains("no SP decryption key"), "{variant}: {err}");
            // Wrong SP key: decryption fails.
            let wrong = rsa_keys::generate_rsa2048().unwrap();
            let wrong_pem = rsa_keys::private_key_pkcs1_pem(&wrong).unwrap();
            let mut o2 = opts(now);
            o2.sp_private_key_pem = Some(&wrong_pem);
            assert!(
                validate_saml_response_xml(&xml, &idp_cert, &o2).is_err(),
                "{variant}"
            );
        }
    }

    #[test]
    fn encrypted_unsigned_assertion_rejected() {
        let (_idp_key, idp_cert) = test_idp();
        let sp_key = rsa_keys::generate_rsa2048().unwrap();
        let sp_pem = rsa_keys::private_key_pkcs1_pem(&sp_key).unwrap();
        let sp_pub = rsa::PublicKey::from(&sp_key);
        let encrypted = encrypt_saml_assertion_for_test(
            &assertion("2026-12-12T03:05:00Z"),
            &sp_pub,
            "aes256-cbc+rsa-oaep-sha256",
        )
        .unwrap();
        let xml = format!(
            "<samlp:Response xmlns:samlp=\"{PROTOCOL_NS}\" xmlns:saml=\"{ASSERTION_NS}\" ID=\"_r1\">{encrypted}</samlp:Response>"
        );
        let now = parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();
        let mut o = opts(now);
        o.sp_private_key_pem = Some(&sp_pem);
        let err = validate_saml_response_xml(&xml, &idp_cert, &o).unwrap_err();
        assert!(err.contains("not signed"), "{err}");
    }

    fn name_id_xml() -> String {
        format!(
            "<saml:NameID xmlns:saml=\"{ASSERTION_NS}\" \
             Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\" \
             NameQualifier=\"https://idp.example.com\">user@example.com</saml:NameID>"
        )
    }

    #[test]
    fn encrypted_name_id_decrypts_all_variants() {
        let sp_key = rsa_keys::generate_rsa2048().unwrap();
        let sp_pem = rsa_keys::private_key_pkcs1_pem(&sp_key).unwrap();
        let sp_pub = rsa::PublicKey::from(&sp_key);
        for variant in [
            // 3DES + RSA-OAEP and 3DES + RSA-1.5 (task scope), the
            // latter with the EncryptedKey as a sibling element.
            "tripledes-cbc+rsa-oaep-sha256",
            "tripledes-cbc+rsa-1_5+sibling-key",
            "aes256-cbc+rsa-oaep-sha256",
            "aes256-gcm+rsa-oaep-sha1",
        ] {
            let encrypted =
                encrypt_saml_name_id_for_test(&name_id_xml(), &sp_pub, variant).unwrap();
            let node = parse_xml(&encrypted).unwrap();
            let decrypted = decrypt_encrypted_name_id(&node, &sp_pem)
                .unwrap_or_else(|e| panic!("{variant}: {e}"));
            assert_eq!(decrypted.name_id, "user@example.com", "{variant}");
            assert_eq!(
                decrypted.format.as_deref(),
                Some("urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress"),
                "{variant}"
            );
            assert_eq!(
                decrypted.name_qualifier.as_deref(),
                Some("https://idp.example.com"),
                "{variant}"
            );
            // Wrong SP key: key transport fails, never a NameID.
            let wrong = rsa_keys::generate_rsa2048().unwrap();
            let wrong_pem = rsa_keys::private_key_pkcs1_pem(&wrong).unwrap();
            assert!(
                decrypt_encrypted_name_id(&node, &wrong_pem).is_err(),
                "{variant}"
            );
        }
        // Tampered data CipherValue (zeroed, same length): the
        // fixed test session key makes this deterministic — padding
        // or XML validation must reject, never yield the NameID.
        let encrypted =
            encrypt_saml_name_id_for_test(&name_id_xml(), &sp_pub, "tripledes-cbc+rsa-oaep-sha256")
                .unwrap();
        let marker = "<xenc:CipherData><xenc:CipherValue>";
        let start = encrypted.rfind(marker).unwrap() + marker.len();
        let end = encrypted[start..].find("</xenc:CipherValue>").unwrap() + start;
        let zeroed = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(vec![0u8; (end - start) * 3 / 4])
        };
        let tampered = format!("{}{zeroed}{}", &encrypted[..start], &encrypted[end..]);
        let node = parse_xml(&tampered).unwrap();
        assert!(decrypt_encrypted_name_id(&node, &sp_pem).is_err());
    }

    #[test]
    fn encrypted_id_in_signed_assertion_yields_profile() {
        let (idp_key, idp_cert) = test_idp();
        let sp_key = rsa_keys::generate_rsa2048().unwrap();
        let sp_pem = rsa_keys::private_key_pkcs1_pem(&sp_key).unwrap();
        let sp_pub = rsa::PublicKey::from(&sp_key);
        let now = parse_xs_datetime("2026-12-12T03:01:00Z").unwrap();
        let plain_name_id = "<saml:NameID Format=\"urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress\">user@example.com</saml:NameID>";
        for (variant, wrapper) in [
            ("tripledes-cbc+rsa-oaep-sha256", "EncryptedID"),
            // EncryptedNameID element alias + RSA-1.5 transport.
            ("tripledes-cbc+rsa-1_5", "EncryptedNameID"),
        ] {
            let encrypted_id = encrypt_saml_name_id_for_test(&name_id_xml(), &sp_pub, variant)
                .unwrap()
                .replace("EncryptedID", wrapper);
            let assertion_xml =
                assertion("2026-12-12T03:05:00Z").replace(plain_name_id, &encrypted_id);
            assert!(assertion_xml.contains(wrapper), "{variant}");
            let xml =
                sign_saml_response_for_test(&assertion_xml, "ID=\"_r1\"", &idp_key, &idp_cert)
                    .unwrap();
            let mut o = opts(now);
            o.sp_private_key_pem = Some(&sp_pem);
            let profile = validate_saml_response_xml(&xml, &idp_cert, &o)
                .unwrap_or_else(|e| panic!("{variant}/{wrapper}: {e}"));
            assert_eq!(profile["nameID"], "user@example.com", "{variant}");
            assert_eq!(
                profile["nameIDFormat"], "urn:oasis:names:tc:SAML:1.1:nameid-format:emailAddress",
                "{variant}"
            );
            assert_eq!(profile["email"], "user@example.com", "{variant}");
            // Without the SP key: precise error, never a profile.
            let err = validate_saml_response_xml(&xml, &idp_cert, &opts(now)).unwrap_err();
            assert!(err.contains("no SP decryption key"), "{variant}: {err}");
            // Wrong SP key: decryption fails.
            let wrong = rsa_keys::generate_rsa2048().unwrap();
            let wrong_pem = rsa_keys::private_key_pkcs1_pem(&wrong).unwrap();
            let mut o2 = opts(now);
            o2.sp_private_key_pem = Some(&wrong_pem);
            assert!(validate_saml_response_xml(&xml, &idp_cert, &o2).is_err());
        }
        // Plain NameID + EncryptedID together: wrapping attempt.
        let encrypted_id =
            encrypt_saml_name_id_for_test(&name_id_xml(), &sp_pub, "tripledes-cbc+rsa-oaep-sha256")
                .unwrap();
        let both = assertion("2026-12-12T03:05:00Z")
            .replace(plain_name_id, &format!("{plain_name_id}{encrypted_id}"));
        let xml = sign_saml_response_for_test(&both, "ID=\"_r1\"", &idp_key, &idp_cert).unwrap();
        let mut o = opts(now);
        o.sp_private_key_pem = Some(&sp_pem);
        let err = validate_saml_response_xml(&xml, &idp_cert, &o).unwrap_err();
        assert!(err.contains("both NameID and EncryptedID"), "{err}");
    }

    #[test]
    fn doctype_rejected() {
        let (_key, cert) = test_idp();
        let xml = "<!DOCTYPE foo [<!ENTITY x \"y\">]><samlp:Response xmlns:samlp=\"urn:oasis:names:tc:SAML:2.0:protocol\"/>";
        assert!(validate_saml_response_xml(xml, &cert, &opts(0)).is_err());
    }
}
