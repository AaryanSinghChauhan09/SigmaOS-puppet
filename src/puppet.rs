//! Puppet model — `puppet.conf` INI parsing and a Puppet-DSL manifest
//! subset (node/class/define/if + `type { title: attr => value }`
//! resources) producing a resource catalog.

use std::collections::BTreeMap;

// ---------- puppet.conf ----------

/// Parsed `puppet.conf` — INI with `[section]` and `key = value`.
#[derive(Debug, Clone, Default)]
pub struct PuppetConf {
    /// section name → (key → value). Keys lowercased.
    pub sections: BTreeMap<String, BTreeMap<String, String>>,
}

/// Parse puppet.conf text. Supports `;`/`#` comments, `key = value`,
/// `[section]` headers; `key=value` without spaces; quoted values.
pub fn parse_conf(text: &str) -> PuppetConf {
    let mut conf = PuppetConf::default();
    let mut section = String::from("main");
    conf.sections.entry(section.clone()).or_default();
    for raw in text.lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                section = line[1..end].trim().to_lowercase();
                conf.sections.entry(section.clone()).or_default();
            }
            continue;
        }
        // strip trailing inline comment (` ;`/` #`) before unquoting
        for marker in [" ;", " #"] {
            if let Some(pos) = line.find(marker) {
                line = &line[..pos];
                break;
            }
        }
        if let Some(eq) = line.find('=') {
            let key = line[..eq].trim().to_lowercase();
            let mut val = line[eq + 1..].trim().to_string();
            // strip matching surrounding quotes
            if val.len() >= 2 {
                let b = val.as_bytes();
                if (b[0] == b'"' && b[val.len() - 1] == b'"')
                    || (b[0] == b'\'' && b[val.len() - 1] == b'\'')
                {
                    val = val[1..val.len() - 1].to_string();
                }
            }
            conf.sections
                .entry(section.clone())
                .or_default()
                .insert(key, val);
        }
    }
    conf
}

impl PuppetConf {
    /// Lookup a key, checking a specific section then `main` then all.
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        let key = key.to_lowercase();
        self.sections
            .get(section)
            .and_then(|s| s.get(&key))
            .map(String::as_str)
            .or_else(|| {
                self.sections
                    .get("main")
                    .and_then(|s| s.get(&key))
                    .map(String::as_str)
            })
            .or_else(|| {
                self.sections
                    .values()
                    .find_map(|s| s.get(&key))
                    .map(String::as_str)
            })
    }

    /// Common accessors used by `puppet agent`.
    pub fn server(&self) -> Option<&str> {
        self.get("main", "server")
    }
    pub fn certname(&self) -> Option<&str> {
        self.get("main", "certname")
    }
    pub fn environment(&self) -> &str {
        self.get("main", "environment").unwrap_or("production")
    }
    pub fn modulepath(&self) -> Vec<String> {
        self.get("main", "modulepath")
            .unwrap_or("$confdir/modules:$codedir/modules")
            .split(':')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
    pub fn report(&self) -> bool {
        self.get("main", "report")
            .map(|v| matches!(v, "true" | "yes"))
            .unwrap_or(true)
    }
}

// ---------- manifest DSL ----------

/// A Puppet resource attribute value.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// Bare word / string.
    Str(String),
    /// Number.
    Num(f64),
    /// `true`/`false`.
    Bool(bool),
    /// Array `[a, b]`.
    Array(Vec<Value>),
    /// Hash `{ k => v }`.
    Hash(BTreeMap<String, Value>),
    /// Variable `$name` / `${name}`.
    Var(String),
    /// Undef.
    Undef,
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// One resource: `type { title: attr => val, ... }` or
/// `type { title: { nested => 'hash' } }`.
#[derive(Debug, Clone, PartialEq)]
pub struct Resource {
    /// Resource type: `package`, `service`, `file`, `exec`, …
    pub rtype: String,
    /// Title (defaults to name attr if absent).
    pub title: String,
    /// Attributes: name → value.
    pub attrs: BTreeMap<String, Value>,
    /// Line number.
    pub line: usize,
}

/// Manifest statements.
#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// `node 'name' { … }` / `node default { … }`.
    Node {
        name: String,
        body: Vec<Stmt>,
        line: usize,
    },
    /// `class 'name' { … }`.
    Class {
        name: String,
        body: Vec<Stmt>,
        line: usize,
    },
    /// `define 'name' { … }`.
    Define {
        name: String,
        body: Vec<Stmt>,
        line: usize,
    },
    /// `if expr { … } else { … }`.
    If {
        cond: String,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
        line: usize,
    },
    /// Resource declaration.
    Resource(Resource),
    /// `include 'name'` / `require 'name'` / `inherit 'name'`.
    Include { name: String, line: usize },
    /// `$var = expr` assignment.
    Assign {
        var: String,
        value: String,
        line: usize,
    },
}

/// Parsed manifest.
#[derive(Debug, Clone, Default)]
pub struct Manifest {
    pub stmts: Vec<Stmt>,
}

/// Parse errors.
#[derive(Debug, Clone, PartialEq)]
pub enum ManifestError {
    UnexpectedEof { line: usize },
    ExpectedBrace { line: usize },
    ExpectedColon { line: usize, got: String },
    BadResource { line: usize },
    UnclosedString { line: usize },
}

// ---------- lexer ----------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Var(String),
    Num(f64),
    Sym(char),
    Op(&'static str), // => :: .
    Newline,
    Eof,
}

struct Lexer<'a> {
    s: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }
    fn skip_ws_comments(&mut self) {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\r')) {
                self.bump();
            }
            if self.s[self.pos..].starts_with(b"#") {
                while let Some(c) = self.peek() {
                    if c == b'\n' {
                        break;
                    }
                    self.bump();
                }
                continue;
            }
            if self.s[self.pos..].starts_with(b"/*") {
                self.pos += 2;
                while self.pos + 1 < self.s.len() && !self.s[self.pos..].starts_with(b"*/") {
                    self.bump();
                }
                self.pos = (self.pos + 2).min(self.s.len());
                continue;
            }
            break;
        }
    }
    fn next(&mut self) -> Tok {
        self.skip_ws_comments();
        let line = self.line;
        let _ = line;
        match self.peek() {
            None => Tok::Eof,
            Some(b'\n') => {
                self.bump();
                Tok::Newline
            }
            Some(b'"') | Some(b'\'') => {
                let quote = self.bump().unwrap();
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c == quote {
                        let v = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                        self.bump();
                        return Tok::Str(v);
                    }
                    if c == b'\\' {
                        self.bump();
                        self.bump();
                        continue;
                    }
                    self.bump();
                }
                Tok::Str(String::from_utf8_lossy(&self.s[start..]).into_owned())
            }
            Some(b'$') => {
                self.bump();
                if self.peek() == Some(b'{') {
                    self.bump();
                    let start = self.pos;
                    while let Some(c) = self.peek() {
                        if c == b'}' {
                            break;
                        }
                        self.bump();
                    }
                    let v = String::from_utf8_lossy(&self.s[start..self.pos]).into_owned();
                    if self.peek() == Some(b'}') {
                        self.bump();
                    }
                    Tok::Var(v)
                } else {
                    let start = self.pos;
                    while let Some(c) = self.peek() {
                        if c.is_ascii_alphanumeric() || c == b'_' {
                            self.bump();
                        } else {
                            break;
                        }
                    }
                    Tok::Var(String::from_utf8_lossy(&self.s[start..self.pos]).into_owned())
                }
            }
            Some(c) if c.is_ascii_digit() => {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_digit() || c == b'.' {
                        self.bump();
                    } else {
                        break;
                    }
                }
                let v: f64 = String::from_utf8_lossy(&self.s[start..self.pos])
                    .parse()
                    .unwrap_or(0.0);
                Tok::Num(v)
            }
            Some(b'=') => {
                self.bump();
                if self.peek() == Some(b'>') {
                    self.bump();
                    Tok::Op("=>")
                } else {
                    Tok::Sym('=')
                }
            }
            Some(b':') => {
                self.bump();
                if self.peek() == Some(b':') {
                    self.bump();
                    Tok::Op("::")
                } else {
                    Tok::Sym(':')
                }
            }
            Some(b'.') => {
                self.bump();
                Tok::Sym('.')
            }
            Some(c) if c.is_ascii_alphabetic() || c == b'_' => {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' {
                        self.bump();
                    } else {
                        break;
                    }
                }
                Tok::Ident(String::from_utf8_lossy(&self.s[start..self.pos]).into_owned())
            }
            Some(c) => {
                self.bump();
                Tok::Sym(c as char)
            }
        }
    }
}

// ---------- parser ----------

struct P<'a> {
    lex: Lexer<'a>,
    tok: Tok,
    line: usize,
}

impl<'a> P<'a> {
    fn new(text: &'a str) -> Self {
        let mut lex = Lexer {
            s: text.as_bytes(),
            pos: 0,
            line: 1,
        };
        let tok = lex.next();
        Self { lex, tok, line: 1 }
    }
    fn bump(&mut self) -> Tok {
        std::mem::replace(&mut self.tok, self.lex.next())
    }
    fn peek_sym(&self, c: char) -> bool {
        self.tok == Tok::Sym(c)
    }
    fn expect_sym(&mut self, c: char) -> Result<(), ManifestError> {
        if self.peek_sym(c) {
            self.bump();
            Ok(())
        } else {
            Err(ManifestError::ExpectedBrace { line: self.line })
        }
    }
    fn skip_newlines(&mut self) {
        while self.tok == Tok::Newline {
            self.bump();
        }
    }

    fn parse_value(&mut self) -> Value {
        match self.tok.clone() {
            Tok::Str(s) => {
                self.bump();
                Value::Str(s)
            }
            Tok::Num(n) => {
                self.bump();
                Value::Num(n)
            }
            Tok::Var(v) => {
                self.bump();
                Value::Var(v)
            }
            Tok::Ident(id) => {
                self.bump();
                match id.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    "undef" => Value::Undef,
                    _ => Value::Str(id),
                }
            }
            Tok::Sym('[') => {
                self.bump();
                let mut items = Vec::new();
                self.skip_newlines();
                while !self.peek_sym(']') && self.tok != Tok::Eof {
                    items.push(self.parse_value());
                    self.skip_newlines();
                    if self.peek_sym(',') {
                        self.bump();
                    }
                    self.skip_newlines();
                }
                if self.peek_sym(']') {
                    self.bump();
                }
                Value::Array(items)
            }
            Tok::Sym('{') => {
                self.bump();
                let mut map = BTreeMap::new();
                self.skip_newlines();
                while !self.peek_sym('}') && self.tok != Tok::Eof {
                    if let Tok::Ident(k) | Tok::Str(k) = self.tok.clone() {
                        self.bump();
                        if self.tok == Tok::Op("=>") {
                            self.bump();
                            let v = self.parse_value();
                            map.insert(k, v);
                        }
                    } else {
                        self.bump();
                    }
                    self.skip_newlines();
                    if self.peek_sym(',') {
                        self.bump();
                    }
                    self.skip_newlines();
                }
                if self.peek_sym('}') {
                    self.bump();
                }
                Value::Hash(map)
            }
            _ => {
                self.bump();
                Value::Undef
            }
        }
    }

    /// Parse `attr => value, ...` until `}` (closing resource block).
    fn parse_attrs(&mut self) -> BTreeMap<String, Value> {
        let mut attrs = BTreeMap::new();
        self.skip_newlines();
        while !self.peek_sym('}') && self.tok != Tok::Eof {
            // attr name
            let name = match self.tok.clone() {
                Tok::Ident(id) | Tok::Str(id) => {
                    self.bump();
                    id
                }
                _ => {
                    self.bump();
                    continue;
                }
            };
            self.skip_newlines();
            if self.tok == Tok::Op("=>") || self.peek_sym(':') {
                self.bump();
                let v = self.parse_value();
                attrs.insert(name, v);
            } else if self.peek_sym('=') {
                // `attr = value` (less common in manifests)
                self.bump();
                let v = self.parse_value();
                attrs.insert(name, v);
            }
            self.skip_newlines();
            if self.peek_sym(',') {
                self.bump();
            }
            self.skip_newlines();
        }
        attrs
    }

    /// Parse `{ body }` statement list.
    fn parse_body(&mut self) -> Result<Vec<Stmt>, ManifestError> {
        self.expect_sym('{')?;
        let mut body = Vec::new();
        self.skip_newlines();
        while !self.peek_sym('}') && self.tok != Tok::Eof {
            match self.parse_stmt()? {
                Some(s) => body.push(s),
                // ensure progress on unrecognized tokens
                None => {
                    if !matches!(self.tok, Tok::Newline | Tok::Eof) {
                        self.bump();
                    }
                }
            }
            self.skip_newlines();
        }
        if self.peek_sym('}') {
            self.bump();
        }
        Ok(body)
    }

    /// Parse one statement; returns None for stray tokens.
    fn parse_stmt(&mut self) -> Result<Option<Stmt>, ManifestError> {
        self.skip_newlines();
        let line = self.line;
        match self.tok.clone() {
            Tok::Ident(id) => {
                // keywords
                match id.as_str() {
                    "node" | "class" | "define" => {
                        self.bump();
                        self.skip_newlines();
                        // `class { 'name': attrs }` is the class-resource form
                        if id == "class" && self.peek_sym('{') {
                            self.bump();
                            self.skip_newlines();
                            let title = match self.tok.clone() {
                                Tok::Str(s) | Tok::Ident(s) => {
                                    self.bump();
                                    s
                                }
                                _ => String::new(),
                            };
                            self.skip_newlines();
                            if self.peek_sym(':') {
                                self.bump();
                            }
                            let attrs = self.parse_attrs();
                            if self.peek_sym('}') {
                                self.bump();
                            }
                            return Ok(Some(Stmt::Resource(Resource {
                                rtype: "class".to_string(),
                                title,
                                attrs,
                                line,
                            })));
                        }
                        let name = match self.tok.clone() {
                            Tok::Str(s) | Tok::Ident(s) => {
                                self.bump();
                                s
                            }
                            _ => String::new(),
                        };
                        let body = self.parse_body()?;
                        return Ok(Some(match id.as_str() {
                            "node" => Stmt::Node { name, body, line },
                            "class" => Stmt::Class { name, body, line },
                            _ => Stmt::Define { name, body, line },
                        }));
                    }
                    "if" | "unless" => {
                        self.bump();
                        // condition: read until '{'
                        let mut cond = String::new();
                        while !self.peek_sym('{') && self.tok != Tok::Eof {
                            cond.push_str(&format!("{:?} ", self.tok));
                            self.bump();
                        }
                        let then_body = self.parse_body()?;
                        let mut else_body = Vec::new();
                        self.skip_newlines();
                        if let Tok::Ident(w) = self.tok.clone() {
                            if w == "else" {
                                self.bump();
                                self.skip_newlines();
                                if let Tok::Ident(w2) = self.tok.clone() {
                                    if w2 == "if" {
                                        // elsif: nested if parsed as a statement
                                        if let Some(s) = self.parse_stmt()? {
                                            else_body.push(s);
                                        }
                                    } else {
                                        else_body = self.parse_body()?;
                                    }
                                } else {
                                    else_body = self.parse_body()?;
                                }
                            }
                        }
                        return Ok(Some(Stmt::If {
                            cond: cond.trim().to_string(),
                            then_body,
                            else_body,
                            line,
                        }));
                    }
                    "include" | "require" | "inherit" => {
                        self.bump();
                        self.skip_newlines();
                        let name = match self.tok.clone() {
                            Tok::Str(s) | Tok::Ident(s) => {
                                self.bump();
                                s
                            }
                            _ => String::new(),
                        };
                        // consume optional args/hash
                        while !matches!(self.tok, Tok::Newline | Tok::Eof) && !self.peek_sym('}') {
                            self.bump();
                        }
                        return Ok(Some(Stmt::Include { name, line }));
                    }
                    _ => {}
                }
                // resource or assignment
                // lookahead: Ident then '{' or ':' means resource
                // try: clone lexer state for lookahead
                let save = self.save();
                self.bump(); // consume type ident
                self.skip_newlines();
                match self.tok.clone() {
                    Tok::Sym('{') => {
                        // `type { 'title': attrs }` or `type { attrs }`
                        self.bump();
                        self.skip_newlines();
                        // title? Str/Ident followed by ':'
                        let mut title = String::new();
                        let inner_save = self.save();
                        if let Tok::Str(s) | Tok::Ident(s) = self.tok.clone() {
                            self.bump();
                            self.skip_newlines();
                            if self.peek_sym(':') {
                                self.bump();
                                title = s;
                            } else {
                                self.restore(inner_save);
                            }
                        }
                        let attrs = self.parse_attrs();
                        if self.peek_sym('}') {
                            self.bump();
                        }
                        return Ok(Some(Stmt::Resource(Resource {
                            rtype: id,
                            title,
                            attrs,
                            line,
                        })));
                    }
                    Tok::Str(title) | Tok::Ident(title) => {
                        self.bump();
                        self.skip_newlines();
                        if self.peek_sym(':') {
                            self.bump();
                            // title: attrs | title: { hash }
                            self.skip_newlines();
                            let attrs = if self.peek_sym('{') {
                                // inline hash of attrs
                                self.bump();
                                let inner = self.parse_attrs();
                                if self.peek_sym('}') {
                                    self.bump();
                                }
                                inner
                            } else {
                                self.parse_attrs()
                            };
                            if self.peek_sym('}') {
                                self.bump();
                            }
                            return Ok(Some(Stmt::Resource(Resource {
                                rtype: id,
                                title,
                                attrs,
                                line,
                            })));
                        }
                    }
                    _ => {}
                }
                // maybe assignment: $var = ... (var starts with $ handled elsewhere)
                // restore and treat as resource-less stmt
                self.restore(save);
                // assignment `$x = ...` starts with Tok::Var not Ident — unreachable here
                Ok(None)
            }
            Tok::Var(v) => {
                self.bump();
                self.skip_newlines();
                if self.peek_sym('=') {
                    self.bump();
                    // read expression until newline
                    let mut expr = String::new();
                    while !matches!(self.tok, Tok::Newline | Tok::Eof) && !self.peek_sym('}') {
                        expr.push_str(&format!("{:?} ", self.tok));
                        self.bump();
                    }
                    return Ok(Some(Stmt::Assign {
                        var: v,
                        value: expr.trim().to_string(),
                        line,
                    }));
                }
                Ok(None)
            }
            _ => {
                self.bump();
                Ok(None)
            }
        }
    }

    fn save(&self) -> (usize, usize, Tok) {
        (self.lex.pos, self.lex.line, self.tok.clone())
    }
    fn restore(&mut self, (pos, line, tok): (usize, usize, Tok)) {
        self.lex.pos = pos;
        self.lex.line = line;
        self.tok = tok;
    }
}

/// Parse a puppet manifest.
pub fn parse_manifest(text: &str) -> Result<Manifest, ManifestError> {
    let mut p = P::new(text);
    let mut stmts = Vec::new();
    loop {
        p.skip_newlines();
        if p.tok == Tok::Eof {
            break;
        }
        if let Some(s) = p.parse_stmt()? {
            stmts.push(s);
        } else {
            // avoid infinite loop
            if p.tok != Tok::Eof {
                p.bump();
            }
        }
    }
    Ok(Manifest { stmts })
}

/// Flatten manifest to all resources (walking node/class/define bodies).
pub fn all_resources(m: &Manifest) -> Vec<&Resource> {
    fn walk<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a Resource>) {
        for s in stmts {
            match s {
                Stmt::Resource(r) => out.push(r),
                Stmt::Node { body, .. } | Stmt::Class { body, .. } | Stmt::Define { body, .. } => {
                    walk(body, out)
                }
                Stmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    walk(then_body, out);
                    walk(else_body, out);
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&m.stmts, &mut out);
    out
}

/// Find resources of a given type.
pub fn resources_of<'a>(m: &'a Manifest, rtype: &str) -> Vec<&'a Resource> {
    all_resources(m)
        .into_iter()
        .filter(|r| r.rtype == rtype)
        .collect()
}

/// Get an attribute as a string (unquoting Str values).
pub fn attr_str<'a>(r: &'a Resource, name: &str) -> Option<&'a str> {
    r.attrs.get(name).and_then(Value::as_str)
}

/// Validate manifest for common issues.
#[derive(Debug, Clone, PartialEq)]
pub enum PuppetIssue {
    /// Resource with no title and no `name` attribute.
    UntitledResource { rtype: String, line: usize },
    /// `ensure` attribute missing on package/service/file resources.
    MissingEnsure { rtype: String, title: String },
    /// Unknown top-level keyword.
    UnknownKeyword { word: String, line: usize },
    /// Node/class name empty.
    EmptyName { kind: String, line: usize },
}

pub fn validate(m: &Manifest) -> Vec<PuppetIssue> {
    let mut issues = Vec::new();
    for r in all_resources(m) {
        if r.title.is_empty() && !r.attrs.contains_key("name") {
            issues.push(PuppetIssue::UntitledResource {
                rtype: r.rtype.clone(),
                line: r.line,
            });
        }
        if matches!(r.rtype.as_str(), "package" | "service" | "file")
            && !r.attrs.contains_key("ensure")
        {
            issues.push(PuppetIssue::MissingEnsure {
                rtype: r.rtype.clone(),
                title: r.title.clone(),
            });
        }
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "\
[main]
server = puppet.example.com
certname = web01.example.com
environment = production
report = true

[agent]
listen = false
pluginsync = false
";

    #[test]
    fn conf_parse() {
        let c = parse_conf(CONF);
        assert_eq!(c.server(), Some("puppet.example.com"));
        assert_eq!(c.certname(), Some("web01.example.com"));
        assert_eq!(c.environment(), "production");
        assert!(c.report());
        assert_eq!(c.get("agent", "listen"), Some("false"));
        // falls back to main when section lacks key
        assert_eq!(c.get("agent", "server"), Some("puppet.example.com"));
        assert_eq!(c.modulepath().len(), 2);
    }

    const MANIFEST: &str = r#"
node 'web01.example.com' {
  class { 'apache':
    documentroot => '/var/www/html',
    port        => 8080,
    enabled     => true,
  }

  package { 'httpd':
    ensure => 'installed',
  }

  service { 'httpd':
    ensure  => 'running',
    require => Package['httpd'],
  }

  file { '/etc/httpd/conf.d/app.conf':
    ensure  => 'file',
    content => "Listen 8080\n",
    notify => Service['httpd'],
  }
}

class 'apache' {
  $port = 80
  exec { 'apachectl-restart':
    command => '/usr/sbin/apachectl restart',
    path    => ['/usr/sbin', '/usr/bin'],
  }
}
"#;

    #[test]
    fn manifest_parse() {
        let m = parse_manifest(MANIFEST).unwrap();
        let resources = all_resources(&m);
        assert_eq!(resources.len(), 5);
        let pkg = resources.iter().find(|r| r.rtype == "package").unwrap();
        assert_eq!(pkg.title, "httpd");
        assert_eq!(attr_str(pkg, "ensure"), Some("installed"));
        let svc = resources.iter().find(|r| r.rtype == "service").unwrap();
        match svc.attrs.get("require") {
            Some(Value::Str(s)) => assert!(s.contains("Package")),
            other => panic!("unexpected require value: {other:?}"),
        }
        let exec = resources.iter().find(|r| r.rtype == "exec").unwrap();
        match exec.attrs.get("path") {
            Some(Value::Array(items)) => assert_eq!(items.len(), 2),
            other => panic!("unexpected path value: {other:?}"),
        }
    }

    #[test]
    fn node_and_class_structure() {
        let m = parse_manifest(MANIFEST).unwrap();
        assert!(m
            .stmts
            .iter()
            .any(|s| matches!(s, Stmt::Node { name, .. } if name == "web01.example.com")));
        assert!(m
            .stmts
            .iter()
            .any(|s| matches!(s, Stmt::Class { name, .. } if name == "apache")));
        let pkgs = resources_of(&m, "package");
        assert_eq!(pkgs.len(), 1);
    }

    #[test]
    fn conf_edge_cases() {
        let c = parse_conf("server=foo ; comment\nkey = \"quoted val\"\n# full line\n");
        assert_eq!(c.get("main", "server"), Some("foo"));
        assert_eq!(c.get("main", "key"), Some("quoted val"));
    }

    #[test]
    fn validate_manifest() {
        let m = parse_manifest(MANIFEST).unwrap();
        // all package/service/file have ensure → only check no false positives
        let issues = validate(&m);
        assert!(issues
            .iter()
            .all(|i| !matches!(i, PuppetIssue::MissingEnsure { rtype, .. } if rtype == "exec")));
        // a manifest missing ensure
        let bad = parse_manifest("package { 'x': }\n").unwrap();
        assert!(validate(&bad)
            .iter()
            .any(|i| matches!(i, PuppetIssue::MissingEnsure { .. })));
    }
}
