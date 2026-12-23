//! Splitting JavaScript into tokens, so that a quote inside a comment or a
//! regular expression is never taken for the start of a string.
//!
//! This is not a parser: it only needs to know where strings, templates,
//! regular expressions and brackets begin and end. Code it cannot make sense
//! of is stepped over one character at a time, and the work stays
//! proportional to the size of the file whatever the file holds.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A name or a keyword.
    Word,
    Number,
    /// A string in any quotes, or a template without parts.
    Text,
    /// `` `a${ ``, `}b${` and `` }c` ``: the pieces of a template with parts.
    Head,
    Middle,
    Tail,
    Regex,
    Punct,
}

/// No partner: not a bracket, or one that is never closed.
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
pub struct Token {
    pub kind: Kind,
    start: u32,
    end: u32,
    /// For a bracket, its partner. For a template piece, the next piece.
    pair: u32,
}

pub struct Code<'a> {
    source: &'a str,
    pub tokens: Vec<Token>,
}

/// What an open bracket is, which decides what a `/` after its partner means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    /// `(`; true after `if`, `while`, `for` and `with`.
    Paren(bool),
    Bracket,
    /// `{` of statements, a function or a class.
    Block,
    Object,
    Template,
}

/// Longest first, so that `===` is not read as `==` and `=`.
const OPERATORS: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=",
    "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
    "<<", ">>", "**",
];

/// After these words an expression starts, so `/` starts a regular expression.
const BEFORE_EXPRESSION: &[&str] = &[
    "return",
    "typeof",
    "case",
    "do",
    "else",
    "in",
    "instanceof",
    "new",
    "void",
    "delete",
    "throw",
    "yield",
    "await",
    "of",
    "default",
    "extends",
];

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#' | b'\\') || b >= 0x80
}

struct Lexer<'a> {
    bytes: &'a [u8],
    at: usize,
    tokens: Vec<Token>,
    open: Vec<(Open, u32)>,
    /// Whether a `/` after the last closing bracket starts a regular expression.
    regex_after_close: bool,
    /// Up to here, a quote of each kind (`"`, `'`, `` ` ``) or a `/` was found
    /// to have no end. Not searching again keeps the time linear.
    no_end: [usize; 4],
}

pub fn read(source: &str) -> Code<'_> {
    // Positions are kept in 32 bits. Nothing jsdelta reads is near 4 GB.
    let source = source.get(..NONE as usize - 1).unwrap_or(source);
    let mut lexer = Lexer {
        bytes: source.as_bytes(),
        at: 0,
        tokens: Vec::with_capacity(source.len() / 4),
        open: Vec::new(),
        regex_after_close: false,
        no_end: [0; 4],
    };
    lexer.run();
    Code {
        source,
        tokens: lexer.tokens,
    }
}

impl Lexer<'_> {
    fn peek(&self, ahead: usize) -> u8 {
        self.bytes.get(self.at + ahead).copied().unwrap_or(0)
    }

    fn push(&mut self, kind: Kind, end: usize) -> u32 {
        let index = self.tokens.len() as u32;
        self.tokens.push(Token {
            kind,
            start: self.at as u32,
            end: end as u32,
            pair: NONE,
        });
        self.at = end;
        index
    }

    fn text(&self, token: Token) -> &[u8] {
        &self.bytes[token.start as usize..token.end as usize]
    }

    fn last_is(&self, back: usize, what: &str) -> bool {
        self.tokens
            .len()
            .checked_sub(back)
            .is_some_and(|i| self.text(self.tokens[i]) == what.as_bytes())
    }

    fn run(&mut self) {
        if self.bytes.starts_with(b"#!") {
            self.skip_line();
        }
        while self.at < self.bytes.len() {
            match self.bytes[self.at] {
                b if b.is_ascii_whitespace() || b == 0x0b => self.at += 1,
                b'/' => self.slash(),
                quote @ (b'"' | b'\'') => self.string(quote),
                b'`' => self.template(Kind::Head),
                b'}' if matches!(self.open.last(), Some((Open::Template, _))) => {
                    self.template(Kind::Middle);
                }
                b if b.is_ascii_digit() || (b == b'.' && self.peek(1).is_ascii_digit()) => {
                    self.number();
                }
                b if word_byte(b) => self.word(),
                b'(' | b'[' | b'{' => self.opening(),
                b')' | b']' | b'}' => self.closing(),
                _ => self.operator(),
            }
        }
    }

    fn skip_line(&mut self) {
        while self.at < self.bytes.len() && !matches!(self.bytes[self.at], b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn slash(&mut self) {
        match self.peek(1) {
            b'/' => self.skip_line(),
            b'*' => {
                let rest = &self.bytes[self.at + 2..];
                let end = rest.windows(2).position(|w| w == b"*/");
                self.at = end.map_or(self.bytes.len(), |n| self.at + 2 + n + 2);
            }
            _ if self.regex_may_start() && self.at >= self.no_end[3] => match self.regex_end() {
                Ok(end) => {
                    self.push(Kind::Regex, end);
                }
                Err(line_end) => {
                    self.no_end[3] = line_end;
                    self.operator();
                }
            },
            _ => self.operator(),
        }
    }

    /// Whether the code so far ends where a value is expected.
    fn regex_may_start(&self) -> bool {
        let Some(&last) = self.tokens.last() else {
            return true;
        };
        match last.kind {
            Kind::Number | Kind::Text | Kind::Tail | Kind::Regex => false,
            Kind::Head | Kind::Middle => true,
            Kind::Word => {
                let word = self.text(last);
                BEFORE_EXPRESSION.iter().any(|w| w.as_bytes() == word) && !self.last_is(2, ".")
            }
            Kind::Punct => match self.text(last) {
                b")" | b"}" => self.regex_after_close,
                b"]" | b"++" | b"--" => false,
                _ => true,
            },
        }
    }

    /// The end of the regular expression here, or the end of the line it does
    /// not end on.
    fn regex_end(&self) -> Result<usize, usize> {
        let mut in_class = false;
        let mut i = self.at + 1;
        while i < self.bytes.len() {
            match self.bytes[i] {
                b'\n' | b'\r' => return Err(i),
                b'\\' => i += 1,
                b'[' => in_class = true,
                b']' => in_class = false,
                b'/' if !in_class => {
                    i += 1;
                    while self.bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
                        i += 1;
                    }
                    return Ok(i);
                }
                _ => {}
            }
            i += 1;
        }
        Err(self.bytes.len())
    }

    fn string(&mut self, quote: u8) {
        let slot = usize::from(quote == b'\'');
        if self.at < self.no_end[slot] {
            self.at += 1;
            return;
        }
        let mut i = self.at + 1;
        while i < self.bytes.len() {
            match self.bytes[i] {
                // `\` at the end of a line continues the string on the next.
                b'\\' if self.bytes[i + 1..].starts_with(b"\r\n") => i += 2,
                b'\\' => i += 1,
                b'\n' | b'\r' => break,
                b if b == quote => {
                    self.push(Kind::Text, i + 1);
                    return;
                }
                _ => {}
            }
            i += 1;
        }
        self.no_end[slot] = i;
        self.at += 1;
    }

    /// A template from its `` ` ``, or the rest of one from the `}` that ends
    /// a part.
    fn template(&mut self, kind: Kind) {
        if self.at < self.no_end[2] {
            self.at += 1;
            return;
        }
        let mut i = self.at + 1;
        while i < self.bytes.len() {
            match self.bytes[i] {
                b'\\' => i += 1,
                b'`' => {
                    let first = kind == Kind::Head;
                    let index = self.push(if first { Kind::Text } else { Kind::Tail }, i + 1);
                    if !first {
                        self.link(index);
                    }
                    return;
                }
                b'$' if self.bytes.get(i + 1) == Some(&b'{') => {
                    let index = self.push(kind, i + 2);
                    if kind == Kind::Middle {
                        self.link(index);
                    }
                    self.open.push((Open::Template, index));
                    return;
                }
                _ => {}
            }
            i += 1;
        }
        self.no_end[2] = self.bytes.len();
        self.at += 1;
        if kind == Kind::Middle {
            self.open.pop();
        }
    }

    /// Closes the innermost bracket with the token `index`.
    fn link(&mut self, index: u32) -> Option<Open> {
        let (open, start) = self.open.pop()?;
        self.tokens[start as usize].pair = index;
        Some(open)
    }

    fn number(&mut self) {
        let mut i = self.at;
        let hex = matches!(self.peek(1), b'x' | b'X');
        while let Some(&b) = self.bytes.get(i) {
            let sign = matches!(b, b'+' | b'-')
                && !hex
                && i > self.at
                && matches!(self.bytes[i - 1], b'e' | b'E');
            if !(b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || sign) {
                break;
            }
            i += 1;
        }
        self.push(Kind::Number, i);
    }

    fn word(&mut self) {
        // The spaces and line ends outside ASCII that JavaScript knows.
        for space in ["\u{feff}", "\u{a0}", "\u{2028}", "\u{2029}"] {
            if self.bytes[self.at..].starts_with(space.as_bytes()) {
                self.at += space.len();
                return;
            }
        }
        let rest = &self.bytes[self.at..];
        let length = rest.iter().position(|&b| !word_byte(b));
        self.push(Kind::Word, self.at + length.unwrap_or(rest.len()));
    }

    fn opening(&mut self) {
        let open = match self.bytes[self.at] {
            b'(' => Open::Paren(
                ["if", "while", "for", "with"]
                    .iter()
                    .any(|w| self.last_is(1, w))
                    && !self.last_is(2, "."),
            ),
            b'[' => Open::Bracket,
            _ if self.block_may_start() => Open::Block,
            _ => Open::Object,
        };
        let index = self.push(Kind::Punct, self.at + 1);
        self.open.push((open, index));
    }

    /// Whether a `{` here opens statements rather than an object.
    fn block_may_start(&self) -> bool {
        let Some(&last) = self.tokens.last() else {
            return true;
        };
        match last.kind {
            Kind::Word => {
                let word = self.text(last);
                matches!(word, b"do" | b"else")
                    || !BEFORE_EXPRESSION.iter().any(|w| w.as_bytes() == word)
            }
            Kind::Punct => matches!(self.text(last), b")" | b";" | b"{" | b"}" | b"=>"),
            _ => false,
        }
    }

    fn closing(&mut self) {
        let byte = self.bytes[self.at];
        let index = self.push(Kind::Punct, self.at + 1);
        let fits = match self.open.last() {
            Some((Open::Paren(_), _)) => byte == b')',
            Some((Open::Bracket, _)) => byte == b']',
            Some((Open::Block | Open::Object, _)) => byte == b'}',
            Some((Open::Template, _)) | None => false,
        };
        if !fits {
            return;
        }
        let start = self.open.last().map_or(NONE, |(_, start)| *start);
        self.tokens[index as usize].pair = start;
        let open = self.link(index);
        self.regex_after_close = matches!(open, Some(Open::Paren(true) | Open::Block));
    }

    fn operator(&mut self) {
        let rest = &self.bytes[self.at..];
        let known = OPERATORS
            .iter()
            .find(|o| rest.starts_with(o.as_bytes()))
            // `a?.5:1` is a condition, not a chain.
            .filter(|o| **o != "?." || !rest.get(2).is_some_and(u8::is_ascii_digit));
        self.push(Kind::Punct, self.at + known.map_or(1, |o| o.len()));
    }
}

impl<'a> Code<'a> {
    /// A token as it is written.
    pub fn raw(&self, index: usize) -> &'a str {
        self.tokens.get(index).map_or("", |t| {
            self.source
                .get(t.start as usize..t.end as usize)
                .unwrap_or("")
        })
    }

    pub fn kind(&self, index: usize) -> Option<Kind> {
        self.tokens.get(index).map(|t| t.kind)
    }

    /// Whether the token is this operator or bracket.
    pub fn is(&self, index: usize, punct: &str) -> bool {
        self.kind(index) == Some(Kind::Punct) && self.raw(index) == punct
    }

    pub fn is_word(&self, index: usize, word: &str) -> bool {
        self.kind(index) == Some(Kind::Word) && self.raw(index) == word
    }

    /// The partner of a bracket, or the next piece of a template.
    pub fn pair(&self, index: usize) -> Option<usize> {
        let pair = self.tokens.get(index)?.pair;
        (pair != NONE).then_some(pair as usize)
    }

    /// What a string or a piece of a template says, without its quotes and
    /// with its escapes read.
    pub fn value(&self, index: usize) -> String {
        let raw = self.raw(index);
        let end = match self.kind(index) {
            Some(Kind::Text | Kind::Tail) => 1,
            Some(Kind::Head | Kind::Middle) => 2,
            _ => return String::new(),
        };
        unescape(raw.get(1..raw.len() - end).unwrap_or(""))
    }
}

/// Reads the escapes of a string, such as `\/`, `\x2F` and `\u{2F}`.
fn unescape(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(c) = rest.chars().next() else { break };
        rest = &rest[c.len_utf8()..];
        match c {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => {}
            'b' | 'f' | 'v' | '0' => out.push(' '),
            // A line continued on the next.
            '\n' => {}
            '\r' => rest = rest.strip_prefix('\n').unwrap_or(rest),
            'x' | 'u' => {
                let (digits, skip) = match rest.strip_prefix('{').filter(|_| c == 'u') {
                    Some(inner) => {
                        // At most six digits, zeros before them aside.
                        let length = inner.bytes().take(12).position(|b| b == b'}');
                        let length = length.unwrap_or(0);
                        (&inner[..length], length + 2)
                    }
                    None => {
                        let length = if c == 'x' { 2 } else { 4 };
                        (rest.get(..length).unwrap_or(""), length)
                    }
                };
                match u32::from_str_radix(digits, 16) {
                    Ok(code) => {
                        // Half of a pair has no character of its own.
                        out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        rest = &rest[skip..];
                    }
                    Err(_) => out.push(c),
                }
            }
            other => out.push(other),
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(js: &str) -> Vec<String> {
        let code = read(js);
        (0..code.tokens.len())
            .filter(|&i| code.kind(i) == Some(Kind::Text))
            .map(|i| code.value(i))
            .collect()
    }

    #[test]
    fn quotes_in_comments_and_regular_expressions_are_not_strings() {
        assert_eq!(texts("/* don't */ a('x') // it's\n b(\"y\")"), ["x", "y"]);
        assert_eq!(texts(r#"a.replace(/["']/g,"q");b("r")"#), ["q", "r"]);
        assert_eq!(texts(r#"x=/[/"]/.test(s)?"a":"b""#), ["a", "b"]);
        assert_eq!(texts(r#"if(a)/"/.test(b)&&c("d")"#), ["d"]);
        assert_eq!(texts(r#"return/'/.test(b)||"e""#), ["e"]);
        assert_eq!(texts(r#"function f(){}/"/.test(a);g("h")"#), ["h"]);
    }

    #[test]
    fn division_is_not_a_regular_expression() {
        assert_eq!(texts(r#"a=b/c;d="/x/";e=(f)/2+"g""#), ["/x/", "g"]);
        assert_eq!(texts(r#"a[0]/2;"b/c";x={}/1;"d""#), ["b/c", "d"]);
        assert_eq!(texts(r#"i++/2;"a";o.in/2;"b""#), ["a", "b"]);
        assert_eq!(texts(r#"a?.5/2:"x""#), ["x"]);
    }

    #[test]
    fn templates_hold_code_that_holds_templates() {
        let code = read(r#"`/a/${b?`c${"d"}`:{e:"}"}}/f`;"g""#);
        assert_eq!(code.kind(0), Some(Kind::Head));
        assert_eq!(code.value(0), "/a/");
        let tail = code.pair(0).unwrap();
        assert_eq!(
            (code.kind(tail), code.value(tail).as_str()),
            (Some(Kind::Tail), "/f")
        );
        assert_eq!(code.value(tail + 2), "g");
    }

    #[test]
    fn escapes_are_read() {
        assert_eq!(texts(r#""\/a\x2Fb\u002fc\u{2F}d""#), ["/a/b/c/d"]);
        assert_eq!(texts(r#"'it\'s';"\q\u12""#), ["it's", "qu12"]);
        assert_eq!(texts("\"a\\\r\nb\";\"c\\\nd\""), ["ab", "cd"]);
        assert_eq!(texts(r#""\u{110000}\ud83d""#), ["\u{fffd}\u{fffd}"]);
        assert_eq!(texts(r#""\u{""#), ["u{"]);
    }

    #[test]
    fn brackets_know_their_partner() {
        let code = read("f(a,[1,{b:2}])");
        assert_eq!(code.pair(1), Some(code.tokens.len() - 1));
        assert_eq!(code.pair(code.tokens.len() - 1), Some(1));
        assert_eq!(read("(").pair(0), None);
        assert_eq!(read(")").pair(0), None);
    }

    #[test]
    fn broken_code_is_read_to_the_end() {
        for js in [
            "'",
            "\"a\n\"b\"",
            "`${",
            "`${a",
            "`",
            "/",
            "/a",
            "/*",
            "\\",
            "}",
            "${}`",
            "\"\\",
            "é'ü",
            "0x",
            "\u{2028}'a'",
            "`a${b}",
        ] {
            read(js);
        }
        assert_eq!(texts("it's\n\"found\""), ["found"]);
        assert_eq!(texts("a ` b \"found\""), ["found"]);
    }

    #[test]
    fn hostile_code_does_not_take_long() {
        let start = std::time::Instant::now();
        for piece in [
            "=/[", "'\"", "`${", "(\"a\"+", "}", "`", "/*/", "\\", "=/a\\",
        ] {
            read(&piece.repeat(1_000_000 / piece.len()));
        }
        assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
    }
}
