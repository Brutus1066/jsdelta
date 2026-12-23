//! Putting together what code spells out in pieces: `"/users/"+id+"/posts"`,
//! the method an address is called with, and webpack's table of chunk names.

use crate::js::{Code, Kind};
use std::collections::{BTreeMap, BTreeSet};

/// A string, or a sum of strings and other values. Everything only known at
/// run time is written `{}`.
pub struct Text {
    pub text: String,
    /// The tokens it was read from, `end` not included.
    pub start: usize,
    pub end: usize,
}

/// Longer sums are not addresses.
const LONGEST: usize = 4000;
/// Tokens or parts looked at around one string, so that a file made to be
/// slow is not.
const NEARBY: usize = 200;
/// Parts of a chunk's file name, and brackets around one part, at most.
const PARTS: usize = 12;
const DEPTH: usize = 4;

/// Every string of a script, joined with what is added to it.
pub fn texts<'c>(code: &'c Code<'c>) -> impl Iterator<Item = Text> + 'c {
    let mut used = vec![false; code.tokens.len()];
    (0..code.tokens.len()).filter_map(move |start| {
        if used[start] || !is_text(code, start) {
            return None;
        }
        let (text, end) = sum(code, start, &mut used);
        Some(Text { text, start, end })
    })
}

fn is_text(code: &Code, index: usize) -> bool {
    matches!(code.kind(index), Some(Kind::Text | Kind::Head))
}

/// The string or template at `index`, and the token after it.
fn literal(code: &Code, index: usize) -> (String, usize) {
    let mut text = code.value(index);
    let mut at = index;
    while matches!(code.kind(at), Some(Kind::Head | Kind::Middle)) {
        text.push_str("{}");
        match code.pair(at) {
            Some(next) => at = next,
            None => break,
        }
        text.push_str(&code.value(at));
    }
    (text, at + 1)
}

fn sum(code: &Code, start: usize, used: &mut [bool]) -> (String, usize) {
    let (mut text, mut end) = literal(code, start);
    while text.len() < LONGEST {
        if code.is(end, "+") {
            if is_text(code, end + 1) {
                used[end + 1] = true;
                let (more, after) = literal(code, end + 1);
                text.push_str(&more);
                end = after;
            } else if let Some(after) = value_end(code, end + 1) {
                match code.raw(end + 1) {
                    n if after == end + 2 && n.bytes().all(|b| b.is_ascii_digit()) => {
                        text.push_str(n);
                    }
                    _ => text.push_str("{}"),
                }
                end = after;
            } else {
                break;
            }
        } else if code.is(end, ".") && code.is_word(end + 1, "concat") && code.is(end + 2, "(") {
            // What compilers make of a template for old browsers.
            let Some(close) = code.pair(end + 2) else {
                break;
            };
            let mut at = end + 3;
            while at < close && text.len() < LONGEST {
                let after = part_end(code, at, close);
                if is_text(code, at) && literal(code, at).1 == after {
                    used[at] = true;
                    text.push_str(&literal(code, at).0);
                } else {
                    text.push_str("{}");
                }
                at = after + 1;
            }
            end = close + 1;
        } else {
            break;
        }
    }
    (text, end)
}

/// The comma that ends the part of a list or object starting at `at`, or
/// `close`.
fn part_end(code: &Code, mut at: usize, close: usize) -> usize {
    while at < close && !code.is(at, ",") {
        at = match (code.pair(at), code.kind(at)) {
            (Some(partner), Some(Kind::Punct)) if partner > at => partner + 1,
            // The code inside a template is not part of this list.
            (Some(next), Some(Kind::Head | Kind::Middle)) => next,
            _ => at + 1,
        };
    }
    at.min(close)
}

/// The end of the value that starts at `at`, as far as `+` binds: a name,
/// a call, something in brackets. `None` for what is not a plain value.
fn value_end(code: &Code, mut at: usize) -> Option<usize> {
    loop {
        while ["!", "-", "~", "+", "++", "--"]
            .iter()
            .any(|p| code.is(at, p))
            || ["typeof", "void", "await", "new"]
                .iter()
                .any(|w| code.is_word(at, w))
        {
            at += 1;
        }
        at = match code.kind(at)? {
            Kind::Word if ["function", "class", "async"].contains(&code.raw(at)) => return None,
            Kind::Word | Kind::Number | Kind::Regex => at + 1,
            Kind::Text | Kind::Head => literal(code, at).1,
            Kind::Punct if ["(", "[", "{"].contains(&code.raw(at)) => code.pair(at)? + 1,
            _ => return None,
        };
        loop {
            if (code.is(at, ".") || code.is(at, "?.")) && code.kind(at + 1) == Some(Kind::Word) {
                at += 2;
            } else if code.is(at, "?.") {
                at += 1;
            } else if code.is(at, "(") || code.is(at, "[") {
                at = code.pair(at)? + 1;
            } else {
                break;
            }
        }
        if ["*", "/", "%", "**"].iter().any(|p| code.is(at, p)) {
            at += 1;
            continue;
        }
        return (!code.is(at, "=>")).then_some(at);
    }
}

/// The start of the sum that the token at `at` is part of.
fn sum_start(code: &Code, mut at: usize) -> usize {
    for _ in 0..NEARBY {
        let Some(before) = at.checked_sub(2).filter(|_| code.is(at - 1, "+")) else {
            break;
        };
        let Some(start) = value_start(code, before) else {
            break;
        };
        at = start;
    }
    at
}

/// The start of the value that ends with the token at `at`.
fn value_start(code: &Code, mut at: usize) -> Option<usize> {
    for _ in 0..NEARBY {
        let closes = [")", "]", "}"].iter().any(|p| code.is(at, p));
        if closes {
            at = code.pair(at)?;
        } else if matches!(code.kind(at)?, Kind::Punct | Kind::Tail | Kind::Middle) {
            return None;
        }
        let Some(before) = at.checked_sub(1) else {
            return Some(at);
        };
        if code.is(before, ".") || code.is(before, "?.") {
            at = before.checked_sub(1)?;
        } else if closes
            && !code.is(at, "{")
            && (code.kind(before) == Some(Kind::Word) && !code.is_word(before, "return")
                || [")", "]", "}"].iter().any(|p| code.is(before, p)))
        {
            at = before;
        } else {
            return Some(at);
        }
    }
    None
}

const METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

/// The HTTP methods the address in these tokens is called with, as far as
/// the call itself says: `x.post("/a")`, `fetch("/a",{method:"POST"})` and
/// `x({url:"/a",method:"POST"})`.
pub fn methods(code: &Code, start: usize, end: usize) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let start = sum_start(code, start);
    if start < 2 {
        return found;
    }
    if code.is(start - 1, "(") && start > 2 && code.is(start - 3, ".") {
        let name = code.raw(start - 2).to_ascii_uppercase();
        if METHODS[..5].contains(&name.as_str()) {
            found.insert(name);
        }
    }
    if code.is(start - 1, "(") && code.is(end, ",") && code.is(end + 1, "{") {
        found.extend(method_in(code, end + 1));
    }
    if code.is(start - 1, ":") && ["url", "\"url\""].contains(&code.raw(start - 2)) {
        // Back to the `{` of this object.
        let mut at = start - 2;
        for _ in 0..NEARBY {
            let Some(before) = at.checked_sub(1) else {
                break;
            };
            at = match code.pair(before) {
                Some(partner) if partner < before => partner,
                Some(_) if code.is(before, "{") => {
                    found.extend(method_in(code, before));
                    break;
                }
                _ if [")", "]", "}"].iter().any(|p| code.is(before, p)) => break,
                _ => before,
            };
        }
    }
    found
}

/// What the object that opens here gives as its method.
fn method_in(code: &Code, open: usize) -> Option<String> {
    let close = code.pair(open)?;
    let mut at = open + 1;
    for _ in 0..NEARBY {
        if at >= close {
            break;
        }
        let key = code.raw(at).trim_matches('"');
        // jQuery calls it `type`.
        if (key == "method" || key == "type")
            && code.is(at + 1, ":")
            && code.kind(at + 2) == Some(Kind::Text)
        {
            let method = code.value(at + 2).to_ascii_uppercase();
            if METHODS.contains(&method.as_str()) {
                return Some(method);
            }
        }
        // Only up to the next comma, a few steps away in such an object.
        let mut steps = 0;
        while at < close && !code.is(at, ",") {
            at = code.pair(at).filter(|p| *p > at).map_or(at + 1, |p| p + 1);
            steps += 1;
            if steps > NEARBY {
                return None;
            }
        }
        at += 1;
    }
    None
}

/// Whether the string at `index` is given to `JSON.parse`.
pub fn is_parsed_as_json(code: &Code, index: usize) -> bool {
    index >= 2 && code.is(index - 1, "(") && code.is_word(index - 2, "parse")
}

/// What Next.js streams to the page in `self.__next_f.push([1,"..."])`, in
/// one piece: a call may end in the middle of a name.
pub fn next_stream(code: &Code) -> String {
    let mut out = String::new();
    for at in 0..code.tokens.len() {
        if code.is_word(at, "__next_f") {
            // `(self.__next_f=self.__next_f||[]).push([1,"..."])` too.
            let push = (at..at + 12).find(|&i| code.is_word(i, "push"));
            if let Some(push) = push
                && code.is(push + 1, "(")
                && code.is(push + 2, "[")
                && code.raw(push + 3) == "1"
                && code.kind(push + 5) == Some(Kind::Text)
                && !(at + 1..push).any(|i| code.is_word(i, "__next_f"))
            {
                out.push_str(&code.value(push + 5));
            }
        }
    }
    out
}

/// webpack's address for its files: `r.p="https://cdn.example.com/"`.
pub fn public_path(code: &Code) -> Option<String> {
    (0..code.tokens.len())
        .filter(|&i| {
            code.is_word(i, "p")
                && i > 0
                && code.is(i - 1, ".")
                && code.is(i + 1, "=")
                && code.kind(i + 2) == Some(Kind::Text)
        })
        .map(|i| code.value(i + 2))
        .find(|p| p.starts_with("https://") || p.starts_with("http://") || p.starts_with('/'))
}

/// One part of the sum that makes a chunk's file name.
enum Part {
    Fixed(String),
    /// The chunk's id itself.
    Id,
    /// `{12:"ab"}[e]`; with `||e` after it, an id not listed stands for itself.
    Table(BTreeMap<String, String>, bool),
}

/// The files of webpack's lazy-loaded chunks, from the function that names
/// them: `e=>"static/js/"+({12:"admin"}[e]||e)+"."+{12:"9f3a"}[e]+".js"`.
pub fn webpack_chunks(code: &Code) -> BTreeSet<String> {
    let mut starts = BTreeSet::new();
    for at in 0..code.tokens.len() {
        // A table of names that is looked up: `{12:"ab",...}[e]`.
        if code.is(at, "{")
            && code.is(at + 2, ":")
            && code.kind(at + 3) == Some(Kind::Text)
            && let Some(close) = code.pair(at)
            && (code.is(close + 1, "[") || code.is(close + 1, ")"))
        {
            let mut start = at;
            while start > 0 && at - start < DEPTH && code.is(start - 1, "(") {
                start -= 1;
            }
            starts.insert(sum_start(code, start));
        }
        // `r.u=e=>e+".9f.js"` and `r.u=function(e){return ...}`.
        if code.is_word(at, "u") && at > 0 && code.is(at - 1, ".") && code.is(at + 1, "=") {
            let body = (at + 2..at + 10)
                .find(|&i| code.is(i, "=>") || code.is_word(i, "return"))
                .map(|i| i + 1);
            starts.extend(body);
        }
    }
    let mut loaded: Option<BTreeSet<String>> = None;
    let mut found = BTreeSet::new();
    for start in starts {
        let Some(parts) = parts(code, start) else {
            continue;
        };
        let mut ids: BTreeSet<&String> = BTreeSet::new();
        let mut every_id_listed = false;
        for part in &parts {
            if let Part::Table(table, stands_for_itself) = part {
                ids.extend(table.keys());
                every_id_listed |= !stands_for_itself;
            }
        }
        if !every_id_listed {
            // Names without a table: the ids are where chunks are loaded.
            ids.extend(loaded.get_or_insert_with(|| loaded_ids(code)).iter());
        }
        for id in ids {
            let name: Option<String> = parts
                .iter()
                .map(|part| match part {
                    Part::Fixed(text) => Some(text.as_str()),
                    Part::Id => Some(id.as_str()),
                    Part::Table(table, true) => Some(table.get(id).unwrap_or(id).as_str()),
                    Part::Table(table, false) => table.get(id).map(String::as_str),
                })
                .collect();
            // `main.js?v=9f3a` is a script too; style sheets are named alike.
            found.extend(name.filter(|name| {
                let file = name.split('?').next().unwrap_or("");
                file.ends_with(".js") || file.ends_with(".mjs")
            }));
        }
    }
    found
}

/// The ids in calls such as `r.e(12)`.
fn loaded_ids(code: &Code) -> BTreeSet<String> {
    (1..code.tokens.len())
        .filter(|&i| {
            code.is_word(i, "e")
                && code.is(i - 1, ".")
                && code.is(i + 1, "(")
                && code.is(i + 3, ")")
        })
        // `r.e(x)` is a variable, not a chunk called x.
        .filter(|&i| matches!(code.kind(i + 2), Some(Kind::Number | Kind::Text)))
        .filter_map(|i| id(code, i + 2))
        .collect()
}

/// A chunk's id: a name, or a number as JavaScript writes it (`1e3` is 1000).
fn id(code: &Code, at: usize) -> Option<String> {
    match code.kind(at)? {
        Kind::Text => Some(code.value(at)),
        Kind::Word => Some(code.raw(at).to_string()),
        Kind::Number => {
            let number: f64 = code.raw(at).parse().ok()?;
            Some(number.to_string())
        }
        _ => None,
    }
}

/// The parts of a sum, if every one of them is understood.
fn parts(code: &Code, mut at: usize) -> Option<Vec<Part>> {
    let mut all = Vec::new();
    let mut variable = None;
    for _ in 0..PARTS {
        let (part, name, after) = part(code, at, DEPTH)?;
        if let Some(name) = name
            && *variable.get_or_insert(name) != name
        {
            return None;
        }
        all.extend(part);
        if !code.is(after, "+") {
            return Some(all);
        }
        at = after + 1;
    }
    None
}

/// One part, the variable it uses, and the token after it.
fn part<'a>(
    code: &Code<'a>,
    at: usize,
    depth: usize,
) -> Option<(Option<Part>, Option<&'a str>, usize)> {
    match code.kind(at)? {
        Kind::Text => Some((Some(Part::Fixed(code.value(at))), None, at + 1)),
        // `r.p`, the public path, which is added by the caller.
        Kind::Word if code.is(at + 1, ".") && code.is_word(at + 2, "p") => {
            Some((None, None, at + 3))
        }
        Kind::Word => Some((Some(Part::Id), Some(code.raw(at)), at + 1)),
        Kind::Punct if code.is(at, "{") => {
            let close = code.pair(at)?;
            looked_up(code, table(code, at, close)?, close + 1)
        }
        Kind::Punct if code.is(at, "(") => {
            let close = code.pair(at)?;
            if code.is(at + 2, "===") {
                let (table, name) = compared(code, at + 1, close)?;
                return Some((Some(Part::Table(table, true)), Some(name), close + 1));
            }
            let (inner, name, after) = if code.is(at + 1, "{") && code.pair(at + 1)? + 1 == close {
                // `({...})[e]`
                return looked_up(code, table(code, at + 1, close - 1)?, close + 1);
            } else {
                part(code, at + 1, depth.checked_sub(1)?)?
            };
            (after == close).then_some((inner, name, close + 1))
        }
        _ => None,
    }
}

/// `e===12?"admin":e===87?"team":e`, which newer versions write for a short
/// table of names.
fn compared<'a>(
    code: &Code<'a>,
    mut at: usize,
    close: usize,
) -> Option<(BTreeMap<String, String>, &'a str)> {
    let mut table = BTreeMap::new();
    let name = code.raw(at);
    while at < close {
        if !code.is_word(at, name) {
            return None;
        }
        if at + 1 == close {
            return Some((table, name));
        }
        let shaped = code.is(at + 1, "===")
            && code.is(at + 3, "?")
            && code.kind(at + 4) == Some(Kind::Text)
            && code.is(at + 5, ":");
        if !shaped {
            return None;
        }
        table.insert(id(code, at + 2)?, code.value(at + 4));
        at += 6;
    }
    None
}

/// `[e]` or `[e]||e` after a table.
fn looked_up<'a>(
    code: &Code<'a>,
    table: BTreeMap<String, String>,
    at: usize,
) -> Option<(Option<Part>, Option<&'a str>, usize)> {
    let name = code.raw(at + 1);
    if !(code.is(at, "[") && code.kind(at + 1) == Some(Kind::Word) && code.is(at + 2, "]")) {
        return None;
    }
    let or_itself = code.is(at + 3, "||") && code.is_word(at + 4, name);
    let after = if or_itself { at + 5 } else { at + 3 };
    Some((Some(Part::Table(table, or_itself)), Some(name), after))
}

fn table(code: &Code, open: usize, close: usize) -> Option<BTreeMap<String, String>> {
    let mut table = BTreeMap::new();
    let mut at = open + 1;
    while at < close {
        if !(code.is(at + 1, ":") && code.kind(at + 2) == Some(Kind::Text)) {
            return None;
        }
        table.insert(id(code, at)?, code.value(at + 2));
        at += 4;
    }
    Some(table)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::js::read;

    fn all(js: &str) -> Vec<String> {
        texts(&read(js)).map(|t| t.text).collect()
    }

    fn files(js: &str) -> Vec<String> {
        webpack_chunks(&read(js)).into_iter().collect()
    }

    /// The methods of the first string that starts with `/`.
    fn called(js: &str) -> String {
        let code = read(js);
        let text = texts(&code).find(|t| t.text.starts_with('/')).unwrap();
        let found: Vec<String> = methods(&code, text.start, text.end).into_iter().collect();
        found.join(" ")
    }

    #[test]
    fn a_sum_is_one_text() {
        assert_eq!(all(r#"f("/a/"+e.id+"/b")"#), ["/a/{}/b"]);
        assert_eq!(all(r#"f(x+"/a/"+g(e,[1])[0].c+"/b",2)"#), ["/a/{}/b"]);
        assert_eq!(
            all(r#""/a/".concat(e,"/b/").concat(f(1,2))"#),
            ["/a/{}/b/{}"]
        );
        assert_eq!(
            all(r#""/a/".concat(e?"x":"y","/b")"#),
            ["/a/{}/b", "x", "y"]
        );
        assert_eq!(all(r#"`/a/${e.id}/`+t+"/c""#), ["/a/{}/{}/c"]);
        assert_eq!(all(r#""/v"+2+"/a""#), ["/v2/a"]);
        assert_eq!(all(r#""/a"+(q?"?b=1":"")"#), ["/a{}", "?b=1", ""]);
        assert_eq!(all(r#""/a/"+i*2+"/b""#), ["/a/{}/b"]);
        assert_eq!(all(r#""a"==b+"c""#), ["a", "c"]);
        assert_eq!(all(r#"["/a","/b"]"#), ["/a", "/b"]);
        assert_eq!(all(r#"`/x/${`/y/${z}`}`"#), ["/x/{}", "/y/{}"]);
    }

    #[test]
    fn methods_are_read_from_the_call() {
        assert_eq!(called(r#"a.post("/x",{b:1})"#), "POST");
        assert_eq!(called(r#"a.delete(b+"/x/"+c)"#), "DELETE");
        assert_eq!(called(r#"fetch("/x",{headers:{a:1},method:"PUT"})"#), "PUT");
        assert_eq!(called(r#"fetch(`/x/${a}`,{method:"post",body:b})"#), "POST");
        assert_eq!(
            called(r#"a({method:"PATCH",data:{e:[1]},url:"/x"})"#),
            "PATCH"
        );
        assert_eq!(called(r#"$.ajax({url:"/x",type:"POST"})"#), "POST");
        assert_eq!(called(r#"fetch("/x")"#), "");
        assert_eq!(called(r#"fetch("/x",{body:{method:"POST"}})"#), "");
        assert_eq!(called(r#"[{method:"POST"},{url:"/x"}]"#), "");
        assert_eq!(called(r#"a.test("/x")"#), "");
        assert_eq!(called(r#""/x""#), "");
    }

    #[test]
    fn webpack_names_its_chunks_in_many_ways() {
        // Named chunks use the name, the others their number.
        assert_eq!(
            files(r#"r.u=e=>"js/"+({12:"admin"}[e]||e)+"."+{12:"9f",87:"a1"}[e]+".js""#),
            ["js/87.a1.js", "js/admin.9f.js"]
        );
        assert_eq!(
            files(r#"r.u=e=>"c/"+(({12:"x"})[e]||e)+"-"+({12:"9f",1e3:"a1"})[e]+".js""#),
            ["c/1000-a1.js", "c/x-9f.js"]
        );
        // webpack 5.114, and a hash that is not part of the name.
        assert_eq!(
            files(
                r#"r.u=e=>"js/"+(e===12?"admin":e===5?"team":e)+"."+{5:"b2",12:"9f",87:"a1"}[e]+".js""#
            ),
            ["js/87.a1.js", "js/admin.9f.js", "js/team.b2.js"]
        );
        assert_eq!(
            files(r#"r.u=function(e){return"x/"+(e===6?"staff":e)+".js?v="+{4:"43",6:"e6"}[e]}"#),
            ["x/4.js?v=43", "x/staff.js?v=e6"]
        );
        // webpack 4.
        assert_eq!(
            files(
                r#"s.src=function(e){return i.p+"js/"+({}[e]||e)+"."+{3:"b2"}[e]+".chunk.js"}(e)"#
            ),
            ["js/3.b2.chunk.js"]
        );
        assert_eq!(
            files(r#"r.u=e=>""+{a:"1f",b:"2f"}[e]+".js""#),
            ["1f.js", "2f.js"]
        );
        // Next.js names a few chunks one by one before the table.
        assert_eq!(
            files(r#"r.u=e=>5===e?"c/5-aa.js":"c/"+e+"."+{6:"bb"}[e]+".js""#),
            ["c/6.bb.js"]
        );
        // One chunk, or no hash in the name: the ids are in the calls.
        assert_eq!(
            files(r#"r.u=e=>e+".9f.js";r.e(787).then(a);r.e("b").then(c);r.e(x)"#),
            ["787.9f.js", "b.9f.js"]
        );
        // Style sheets, and tables that are something else.
        assert!(files(r#"r.miniCssF=e=>"css/"+{1:"a"}[e]+".css""#).is_empty());
        assert!(files(r#"a={1:"b"}[c];d={x:"y"}[k]+z+".js""#).is_empty());
    }

    #[test]
    fn next_streams_its_data_in_pieces() {
        let code = read(
            r#"(self.__next_f=self.__next_f||[]).push([0]);self.__next_f.push([1,"3:I[1,[\"static/chu"]);
               self.__next_f.push([1,"nks/9.js\"]]\n"])"#,
        );
        assert_eq!(next_stream(&code), "3:I[1,[\"static/chunks/9.js\"]]\n");
    }

    #[test]
    fn hostile_code_does_not_take_long() {
        let start = std::time::Instant::now();
        for piece in [
            "(\"/a\"+",
            "\"/a\"+(",
            "{1:\"a\"}[e]+",
            "`/a${",
            "({",
            "a.post(\"/x\",{",
            "url:\"/x\",",
            "\"/a\".concat(",
            "r.u=e=>",
            "{url:\"/x\",a:[",
            "__next_f.push([1,\"a\"]);",
            "a+(((((",
            "({1:\"a\"}[e]+",
            "a.b.c(\"/x\")+",
        ] {
            let js = piece.repeat(400_000 / piece.len());
            let code = read(&js);
            for text in texts(&code) {
                methods(&code, text.start, text.end);
            }
            webpack_chunks(&code);
            next_stream(&code);
            public_path(&code);
            assert!(
                start.elapsed().as_secs() < 20,
                "{piece}: {:?}",
                start.elapsed()
            );
        }
    }
}
