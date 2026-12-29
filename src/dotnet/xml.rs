use crate::value::Value;

use super::{
    DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, InvokeResult, wrap_obj,
};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(XmlDocumentType);
}

/// Cast a PowerShell value to an `[xml]` document (`System.Xml.XmlDocument`).
pub fn cast_to_xml(val: Value) -> Result<Value, String> {
    if let Value::DotNetObj(obj) = &val {
        let is_doc = obj
            .lock()
            .map(|g| g.type_name() == "System.Xml.XmlDocument")
            .unwrap_or(false);
        if is_doc {
            return Ok(val);
        }
    }
    let text = match val {
        Value::Null => return Err("cannot convert null to [xml]".into()),
        Value::String(s) => s,
        Value::Array(items) => items
            .iter()
            .map(Value::to_ps_string)
            .collect::<Vec<_>>()
            .join("\n"),
        Value::RawBytes(b) => String::from_utf8_lossy(&b).into_owned(),
        other => other.to_ps_string(),
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    parse_document(text).map(|doc| wrap_obj(doc))
}

struct XmlDocumentType;

impl DotNetType for XmlDocumentType {
    fn full_name(&self) -> &'static str {
        "System.Xml.XmlDocument"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["xml", "xmldocument"]
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let text = args.first().map(Value::to_ps_string).unwrap_or_default();
        cast_to_xml(Value::String(text)).map_err(DotNetError::arg)
    }
}

#[derive(Debug, Clone)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlChild>,
}

#[derive(Debug, Clone)]
enum XmlChild {
    Elem(XmlNode),
    Text(String),
}

#[derive(Debug)]
struct XmlDocument {
    root: XmlNode,
}

impl XmlNode {
    fn local_name(&self) -> &str {
        self.name.rsplit(':').next().unwrap_or(&self.name)
    }

    fn name_matches(&self, prop: &str) -> bool {
        self.name.eq_ignore_ascii_case(prop) || self.local_name().eq_ignore_ascii_case(prop)
    }

    fn inner_text(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            match child {
                XmlChild::Text(t) => out.push_str(t),
                XmlChild::Elem(e) => out.push_str(&e.inner_text()),
            }
        }
        out
    }

    fn inner_xml(&self) -> String {
        let mut out = String::new();
        for child in &self.children {
            match child {
                XmlChild::Text(t) => out.push_str(&escape_xml(t)),
                XmlChild::Elem(e) => out.push_str(&e.outer_xml()),
            }
        }
        out
    }

    fn outer_xml(&self) -> String {
        let mut out = String::new();
        out.push('<');
        out.push_str(&self.name);
        for (k, v) in &self.attrs {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            out.push_str(&escape_xml(v));
            out.push('"');
        }
        if self.children.is_empty() {
            out.push_str(" />");
            return out;
        }
        out.push('>');
        out.push_str(&self.inner_xml());
        out.push_str("</");
        out.push_str(&self.name);
        out.push('>');
        out
    }

    fn child_elements(&self, prop: &str) -> Vec<XmlNode> {
        self.children
            .iter()
            .filter_map(|c| match c {
                XmlChild::Elem(e) if e.name_matches(prop) => Some(e.clone()),
                _ => None,
            })
            .collect()
    }

    fn attr_value(&self, prop: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(prop) || local_of(k).eq_ignore_ascii_case(prop))
            .map(|(_, v)| v.as_str())
    }

    fn elements_by_tag(&self, tag: &str) -> Vec<XmlNode> {
        let mut out = Vec::new();
        if self.name_matches(tag) {
            out.push(self.clone());
        }
        for child in &self.children {
            if let XmlChild::Elem(e) = child {
                out.extend(e.elements_by_tag(tag));
            }
        }
        out
    }

    fn property(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "innertext" | "#text" | "value" => return Value::String(self.inner_text()),
            "innerxml" => return Value::String(self.inner_xml()),
            "outerxml" => return Value::String(self.outer_xml()),
            "name" | "localname" => return Value::String(self.local_name().to_string()),
            "namespaceuri" => return Value::String(String::new()),
            _ => {}
        }
        let kids = self.child_elements(prop);
        if kids.len() == 1 {
            return wrap_obj(XmlElement {
                node: kids.into_iter().next().unwrap(),
            });
        }
        if kids.len() > 1 {
            return Value::Array(
                kids.into_iter()
                    .map(|node| wrap_obj(XmlElement { node }))
                    .collect(),
            );
        }
        if let Some(v) = self.attr_value(prop) {
            return Value::String(v.to_string());
        }
        Value::Null
    }
}

fn local_of(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn nodes_to_value(nodes: Vec<XmlNode>) -> Value {
    match nodes.len() {
        0 => Value::Null,
        1 => wrap_obj(XmlElement {
            node: nodes.into_iter().next().unwrap(),
        }),
        _ => Value::Array(
            nodes
                .into_iter()
                .map(|node| wrap_obj(XmlElement { node }))
                .collect(),
        ),
    }
}

#[derive(Debug)]
struct XmlElement {
    node: XmlNode,
}

impl DotNetObject for XmlDocument {
    fn type_name(&self) -> &'static str {
        "System.Xml.XmlDocument"
    }

    fn to_ps_string(&self) -> String {
        self.root.outer_xml()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "outerxml" => Value::String(self.root.outer_xml()),
            "innerxml" => Value::String(self.root.outer_xml()),
            "innertext" => Value::String(self.root.inner_text()),
            "documentelement" => wrap_obj(XmlElement {
                node: self.root.clone(),
            }),
            _ => {
                if self.root.name_matches(prop) {
                    wrap_obj(XmlElement {
                        node: self.root.clone(),
                    })
                } else {
                    Value::Null
                }
            }
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        if method.eq_ignore_ascii_case("getelementsbytagname") {
            let tag = args.first().map(Value::to_ps_string).unwrap_or_default();
            return Ok(InvokeResult::Value(nodes_to_value(
                self.root.elements_by_tag(&tag),
            )));
        }
        if method.eq_ignore_ascii_case("tostring") {
            return Ok(InvokeResult::Value(Value::String(self.to_ps_string())));
        }
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: format!("{method}()"),
        })
    }
}

impl DotNetObject for XmlElement {
    fn type_name(&self) -> &'static str {
        "System.Xml.XmlElement"
    }

    fn to_ps_string(&self) -> String {
        self.node.inner_text()
    }

    fn is_truthy(&self) -> bool {
        true
    }

    fn get_prop(&self, prop: &str) -> Value {
        self.node.property(prop)
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        if method.eq_ignore_ascii_case("getattribute") {
            let name = args.first().map(Value::to_ps_string).unwrap_or_default();
            let val = self
                .node
                .attr_value(&name)
                .map(|s| Value::String(s.to_string()))
                .unwrap_or(Value::String(String::new()));
            return Ok(InvokeResult::Value(val));
        }
        if method.eq_ignore_ascii_case("getelementsbytagname") {
            let tag = args.first().map(Value::to_ps_string).unwrap_or_default();
            return Ok(InvokeResult::Value(nodes_to_value(
                self.node.elements_by_tag(&tag),
            )));
        }
        if method.eq_ignore_ascii_case("tostring") {
            return Ok(InvokeResult::Value(Value::String(self.to_ps_string())));
        }
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: format!("{method}()"),
        })
    }
}

struct XmlParser<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> XmlParser<'a> {
    fn parse_document(mut self) -> Result<XmlDocument, String> {
        self.skip_misc()?;
        let root = self.parse_element()?;
        self.skip_misc()?;
        if self.i < self.s.len() {
            return Err("unexpected trailing content after root element".into());
        }
        Ok(XmlDocument { root })
    }

    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn starts_with(&self, prefix: &str) -> bool {
        self.rest().starts_with(prefix)
    }

    fn bump(&mut self, n: usize) {
        self.i += n;
    }

    fn skip_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            if self.starts_with("<?") {
                self.skip_until("?>")?;
                continue;
            }
            if self.starts_with("<!--") {
                self.skip_until("-->")?;
                continue;
            }
            if self.starts_with("<![CDATA[") {
                return Err("CDATA outside element text".into());
            }
            if self.starts_with("<!") {
                self.skip_until(">")?;
                continue;
            }
            break;
        }
        Ok(())
    }

    fn skip_ws(&mut self) {
        let extra = self
            .rest()
            .chars()
            .take_while(|c| c.is_whitespace())
            .count();
        let bytes: usize = self.rest().chars().take(extra).map(|c| c.len_utf8()).sum();
        self.i += bytes;
    }

    fn skip_until(&mut self, marker: &str) -> Result<(), String> {
        if let Some(rel) = self.rest().find(marker) {
            self.i += rel + marker.len();
            Ok(())
        } else {
            Err(format!("unterminated '{marker}'"))
        }
    }

    fn parse_element(&mut self) -> Result<XmlNode, String> {
        if !self.starts_with("<") {
            return Err("expected '<'".into());
        }
        self.bump(1);
        let name = self.read_name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            if self.starts_with("/>") {
                self.bump(2);
                return Ok(XmlNode {
                    name,
                    attrs,
                    children: Vec::new(),
                });
            }
            if self.starts_with(">") {
                self.bump(1);
                break;
            }
            let aname = self.read_name()?;
            self.skip_ws();
            if !self.starts_with("=") {
                return Err(format!("expected '=' after attribute '{aname}'"));
            }
            self.bump(1);
            self.skip_ws();
            let aval = self.read_quoted()?;
            attrs.push((aname, aval));
        }
        let mut children = Vec::new();
        loop {
            if self.starts_with("</") {
                self.bump(2);
                let end_name = self.read_name()?;
                self.skip_ws();
                if !self.starts_with(">") {
                    return Err(format!("expected '>' after </{end_name}"));
                }
                self.bump(1);
                if !end_name.eq_ignore_ascii_case(&name) {
                    return Err(format!("mismatched end tag </{end_name}> for <{name}>"));
                }
                break;
            }
            if self.starts_with("<![CDATA[") {
                self.bump("<![CDATA[".len());
                let text = if let Some(rel) = self.rest().find("]]>") {
                    let text = self.rest()[..rel].to_string();
                    self.i += rel + 3;
                    text
                } else {
                    return Err("unterminated CDATA".into());
                };
                children.push(XmlChild::Text(text));
                continue;
            }
            if self.starts_with("<!--") {
                self.skip_until("-->")?;
                continue;
            }
            if self.starts_with("<?") {
                self.skip_until("?>")?;
                continue;
            }
            if self.starts_with("<") {
                children.push(XmlChild::Elem(self.parse_element()?));
                continue;
            }
            if self.i >= self.s.len() {
                return Err(format!("unterminated element <{name}>"));
            }
            let text = self.read_text()?;
            if !text.is_empty() {
                children.push(XmlChild::Text(text));
            }
        }
        Ok(XmlNode {
            name,
            attrs,
            children,
        })
    }

    fn read_name(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let mut end = 0;
        for (idx, ch) in rest.char_indices() {
            let ok = if idx == 0 {
                ch.is_ascii_alphabetic() || ch == '_' || ch == ':'
            } else {
                ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '-' | '.')
            };
            if !ok {
                end = idx;
                break;
            }
            end = idx + ch.len_utf8();
        }
        if end == 0 {
            return Err("expected XML name".into());
        }
        let name = rest[..end].to_string();
        self.i += end;
        Ok(name)
    }

    fn read_quoted(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let quote = rest.chars().next().ok_or("unterminated attribute value")?;
        if quote != '"' && quote != '\'' {
            return Err("attribute value must be quoted".into());
        }
        self.bump(quote.len_utf8());
        let rest = self.rest();
        let rel = rest.find(quote).ok_or("unterminated attribute value")?;
        let raw = &rest[..rel];
        self.i += rel + quote.len_utf8();
        decode_entities(raw)
    }

    fn read_text(&mut self) -> Result<String, String> {
        let rest = self.rest();
        let rel = rest.find('<').unwrap_or(rest.len());
        let raw = &rest[..rel];
        self.i += rel;
        decode_entities(raw)
    }
}

fn parse_document(input: &str) -> Result<XmlDocument, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty XML".into());
    }
    XmlParser { s: trimmed, i: 0 }
        .parse_document()
        .map_err(|e| format!("invalid XML: {e}"))
}

fn decode_entities(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel) = s[i + 1..].find(';') {
                let body = &s[i + 1..i + 1 + rel];
                let ch = if let Some(hex) =
                    body.strip_prefix("#x").or_else(|| body.strip_prefix("#X"))
                {
                    let cp = u32::from_str_radix(hex, 16)
                        .map_err(|_| format!("bad XML entity '&{body};'"))?;
                    char::from_u32(cp).ok_or_else(|| format!("bad XML entity '&{body};'"))?
                } else if let Some(dec) = body.strip_prefix('#') {
                    let cp = dec
                        .parse::<u32>()
                        .map_err(|_| format!("bad XML entity '&{body};'"))?;
                    char::from_u32(cp).ok_or_else(|| format!("bad XML entity '&{body};'"))?
                } else {
                    match body {
                        "lt" => '<',
                        "gt" => '>',
                        "amp" => '&',
                        "quot" => '"',
                        "apos" => '\'',
                        _ => return Err(format!("unknown XML entity '&{body};'")),
                    }
                };
                out.push(ch);
                i += 1 + rel + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}
