// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Rich text from a guest, rewritten before a host's programs see it.
//!
//! RTF is a small language, and the program that pastes it runs its own reader over the bytes: a
//! word processor follows links of any scheme, decodes embedded pictures and objects, and some
//! fetch what a field or a template names. None of that is text formatting. `rewrite` reads the
//! guest's RTF with a reader of its own and writes a new document that holds nothing but text,
//! the control words listed in `KEPT` (fonts, colours, character and paragraph formatting, simple
//! tables) and links to `http`, `https` and `mailto` addresses, written out afresh. Every other
//! control word is left out; a group that is a picture, an object, a field's instruction or any
//! destination a reader may skip (`\*`) is left out whole. What cannot be read to its end (raw
//! binary, braces that do not match, nesting too deep) gives `None`, and the host pastes the
//! plain text that travels beside it.
//!
//! By construction the output has no control word outside `KEPT` and `LINK`: the tests hold a
//! hostile sample against that.

/// The deepest nesting of groups read. Documents from editors stay far below it.
const DEEPEST: usize = 64;
/// The longest address a link may carry.
const LONGEST_LINK: usize = 2048;

/// The control words that pass, with their number if they have one.
const KEPT: &[&str] = &[
    // The header and its tables.
    "rtf",
    "ansi",
    "mac",
    "pc",
    "pca",
    "ansicpg",
    "cocoartf",
    "cocoatextscaling",
    "cocoaplatform",
    "deff",
    "deflang",
    "deflangfe",
    "uc",
    "u",
    "fonttbl",
    "f",
    "fnil",
    "froman",
    "fswiss",
    "fmodern",
    "fscript",
    "fdecor",
    "ftech",
    "fbidi",
    "fcharset",
    "fprq",
    "colortbl",
    "red",
    "green",
    "blue",
    // Characters.
    "plain",
    "b",
    "i",
    "ul",
    "ulnone",
    "uld",
    "uldb",
    "ulw",
    "strike",
    "striked",
    "super",
    "sub",
    "nosupersub",
    "up",
    "dn",
    "fs",
    "cf",
    "cb",
    "highlight",
    "caps",
    "scaps",
    "outl",
    "shad",
    "expnd",
    "expndtw",
    "kerning",
    "charscalex",
    "lang",
    "langfe",
    "langnp",
    "langfenp",
    "noproof",
    "rtlch",
    "ltrch",
    "loch",
    "hich",
    "dbch",
    "af",
    "afs",
    "ab",
    "ai",
    // Paragraphs.
    "par",
    "pard",
    "line",
    "tab",
    "ql",
    "qr",
    "qc",
    "qj",
    "li",
    "ri",
    "fi",
    "lin",
    "rin",
    "sb",
    "sa",
    "sl",
    "slmult",
    "tx",
    "tqr",
    "tqc",
    "tqdec",
    "pardirnatural",
    "partightenfactor",
    "keep",
    "keepn",
    "widctlpar",
    "nowidctlpar",
    "rtlpar",
    "ltrpar",
    "sect",
    "sectd",
    "page",
    // Simple tables.
    "trowd",
    "trgaph",
    "trleft",
    "trql",
    "trqc",
    "trqr",
    "cellx",
    "cell",
    "row",
    "intbl",
    "itap",
    "nestcell",
    "nestrow",
    "lastrow",
    // Named characters.
    "emdash",
    "endash",
    "emspace",
    "enspace",
    "qmspace",
    "bullet",
    "lquote",
    "rquote",
    "ldblquote",
    "rdblquote",
    "zwj",
    "zwnj",
    "ltrmark",
    "rtlmark",
];

/// Destinations whose whole group is left out, besides every `\*` group: what they hold is not
/// text of the document, or is bytes for another reader (pictures, objects, shapes, instructions).
const LEFT_OUT: &[&str] = &[
    "pict",
    "object",
    "objdata",
    "objclass",
    "objname",
    "objalias",
    "objsect",
    "objtime",
    "result",
    "shp",
    "shpinst",
    "shprslt",
    "shppict",
    "nonshppict",
    "shpgrp",
    "sp",
    "sn",
    "sv",
    "do",
    "fldinst",
    "datafield",
    "datastore",
    "template",
    "info",
    "stylesheet",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "xmlnstbl",
    "filetbl",
    "revtbl",
    "header",
    "headerl",
    "headerr",
    "headerf",
    "footer",
    "footerl",
    "footerr",
    "footerf",
    "footnote",
    "annotation",
    "atnid",
    "atnauthor",
    "atnref",
    "atrfstart",
    "atrfend",
    "bkmkstart",
    "bkmkend",
    "tc",
    "tcn",
    "xe",
    "rxe",
    "txe",
    "private",
    "pn",
    "pntext",
    "pntxta",
    "pntxtb",
    "falt",
    "panose",
    "fontemb",
    "fontfile",
    "upr",
    "ud",
    "mmath",
    "mmathPr",
    "userprops",
    "docvar",
    "background",
    "ftnsep",
    "ftnsepc",
    "ftncn",
    "aftnsep",
    "aftnsepc",
    "aftncn",
    "formfield",
    "passwordhash",
    "writereservhash",
    "wgrffmtfilter",
    "pgdsctbl",
    "comment",
    "doccomm",
    "author",
    "operator",
    "title",
    "subject",
    "keywords",
    "company",
    "manager",
    "category",
    "hlinkbase",
    "creatim",
    "revtim",
    "printim",
    "buptim",
];

struct Bad;

enum Token<'a> {
    Open,
    Close,
    /// A control word with its number, if it has one.
    Word(&'a str, Option<i64>),
    /// `\'hh`: one byte of the document's code page.
    Byte(u8),
    /// A control symbol: a backslash and one character that is no letter.
    Symbol(u8),
    Text(&'a [u8]),
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn next(&mut self) -> Result<Option<Token<'a>>, Bad> {
        let Some(&first) = self.data.get(self.at) else { return Ok(None) };
        self.at += 1;
        match first {
            b'{' => Ok(Some(Token::Open)),
            b'}' => Ok(Some(Token::Close)),
            b'\\' => self.control().map(Some),
            _ => {
                let start = self.at - 1;
                while self.data.get(self.at).is_some_and(|byte| !matches!(byte, b'{' | b'}' | b'\\')) {
                    self.at += 1;
                }
                Ok(Some(Token::Text(&self.data[start..self.at])))
            }
        }
    }

    fn control(&mut self) -> Result<Token<'a>, Bad> {
        let &first = self.data.get(self.at).ok_or(Bad)?;
        if !first.is_ascii_alphabetic() {
            self.at += 1;
            if first != b'\'' {
                return Ok(Token::Symbol(first));
            }
            let digits = self.data.get(self.at..self.at + 2).ok_or(Bad)?;
            self.at += 2;
            let digits = std::str::from_utf8(digits).map_err(|_| Bad)?;
            return u8::from_str_radix(digits, 16).map(Token::Byte).map_err(|_| Bad);
        }
        let start = self.at;
        while self.data.get(self.at).is_some_and(u8::is_ascii_alphabetic) {
            self.at += 1;
        }
        // Letters only, so the slice is UTF-8.
        let word = std::str::from_utf8(&self.data[start..self.at]).map_err(|_| Bad)?;
        let digits = self.at;
        if self.data.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        while self.data.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        let number = &self.data[digits..self.at];
        if word.len() > 32 || number.len() > 11 {
            return Err(Bad);
        }
        let number = match number {
            [] => None,
            [b'-'] => return Err(Bad),
            _ => Some(std::str::from_utf8(number).ok().and_then(|n| n.parse().ok()).ok_or(Bad)?),
        };
        // One space ends a control word and is no text.
        if self.data.get(self.at) == Some(&b' ') {
            self.at += 1;
        }
        // Raw bytes follow `\binN`: nothing a clipboard's text needs, and nothing to read past
        // safely when the count lies.
        if word == "bin" { Err(Bad) } else { Ok(Token::Word(word, number)) }
    }

    /// Reads past the rest of the group that is open, to after its closing brace.
    fn skip(&mut self, mut depth: usize) -> Result<(), Bad> {
        let mut open = 1usize;
        while open > 0 {
            match self.next()?.ok_or(Bad)? {
                Token::Open => {
                    open += 1;
                    depth += 1;
                    if depth > DEEPEST {
                        return Err(Bad);
                    }
                }
                Token::Close => {
                    open -= 1;
                    depth = depth.saturating_sub(1);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The text of the rest of the open group, without control words: a field's instruction.
    fn words(&mut self, mut depth: usize) -> Result<Vec<u8>, Bad> {
        let (mut open, mut text) = (1usize, Vec::new());
        while open > 0 {
            match self.next()?.ok_or(Bad)? {
                Token::Open => {
                    open += 1;
                    depth += 1;
                    if depth > DEEPEST {
                        return Err(Bad);
                    }
                }
                Token::Close => {
                    open -= 1;
                    depth = depth.saturating_sub(1);
                }
                Token::Text(bytes) if text.len() + bytes.len() <= 2 * LONGEST_LINK => {
                    text.extend_from_slice(bytes);
                }
                // An escaped or over-long instruction is no link this end writes out.
                Token::Text(_) | Token::Byte(_) | Token::Symbol(_) => text.push(0),
                Token::Word(..) => {}
            }
        }
        Ok(text)
    }
}

fn word_out(out: &mut Vec<u8>, word: &str, number: Option<i64>) {
    out.push(b'\\');
    out.extend_from_slice(word.as_bytes());
    if let Some(number) = number {
        out.extend_from_slice(number.to_string().as_bytes());
    }
    out.push(b' ');
}

fn text_out(out: &mut Vec<u8>, text: &[u8]) {
    for &byte in text {
        match byte {
            b'\t' | b'\n' | b'\r' | 0x20..=0x7e => out.push(byte),
            0x80.. => out.extend_from_slice(format!("\\'{byte:02x}").as_bytes()),
            _ => {}
        }
    }
}

/// The address of a field's instruction if it is a link this end passes: `HYPERLINK "address"`
/// with an `http`, `https` or `mailto` address of plain visible characters.
fn link(instruction: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(instruction).ok()?.trim();
    let address = text.strip_prefix("HYPERLINK")?.trim_start().strip_prefix('"')?.strip_suffix('"')?;
    let scheme = address.split(':').next()?.to_ascii_lowercase();
    let plain = |c: char| c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '{' | '}');
    (matches!(scheme.as_str(), "http" | "https" | "mailto")
        && address.len() <= LONGEST_LINK
        && address.len() > scheme.len() + 1
        && address.chars().all(plain))
    .then_some(address)
}

/// A field: its instruction is read for a link, its result is rewritten as any text is.
fn field(reader: &mut Reader, out: &mut Vec<u8>, depth: usize) -> Result<(), Bad> {
    let (mut instruction, mut result) = (None, Vec::new());
    loop {
        match reader.next()?.ok_or(Bad)? {
            Token::Close => break,
            Token::Open => {
                let start = reader.at;
                let mut first = reader.next()?.ok_or(Bad)?;
                if matches!(first, Token::Symbol(b'*')) {
                    first = reader.next()?.ok_or(Bad)?;
                }
                match first {
                    Token::Close => {}
                    Token::Word("fldinst", _) => instruction = Some(reader.words(depth + 1)?),
                    Token::Word("fldrslt", _) => {
                        result.push(b'{');
                        body(reader, &mut result, depth + 1)?;
                    }
                    _ => {
                        reader.at = start;
                        reader.skip(depth + 1)?;
                    }
                }
            }
            _ => {}
        }
    }
    match instruction.as_deref().and_then(link) {
        Some(address) if !result.is_empty() => {
            out.extend_from_slice(b"{\\field{\\*\\fldinst{HYPERLINK \"");
            out.extend_from_slice(address.as_bytes());
            out.extend_from_slice(b"\"}}{\\fldrslt ");
            out.extend_from_slice(&result);
            out.extend_from_slice(b"}}");
        }
        _ => out.extend_from_slice(&result),
    }
    Ok(())
}

/// A group, from after its opening brace: left out, or rewritten into `out`.
fn group(reader: &mut Reader, out: &mut Vec<u8>, depth: usize) -> Result<(), Bad> {
    if depth > DEEPEST {
        return Err(Bad);
    }
    let start = reader.at;
    match reader.next()?.ok_or(Bad)? {
        Token::Symbol(b'*') => reader.skip(depth),
        Token::Word(word, _) if LEFT_OUT.contains(&word) => reader.skip(depth),
        Token::Word("field", _) => field(reader, out, depth),
        _ => {
            reader.at = start;
            out.push(b'{');
            body(reader, out, depth)
        }
    }
}

/// The rest of an open group, rewritten into `out` with its closing brace.
fn body(reader: &mut Reader, out: &mut Vec<u8>, depth: usize) -> Result<(), Bad> {
    loop {
        match reader.next()?.ok_or(Bad)? {
            Token::Open => group(reader, out, depth + 1)?,
            Token::Close => {
                out.push(b'}');
                return Ok(());
            }
            Token::Word(word, number) if KEPT.contains(&word) => word_out(out, word, number),
            Token::Word(..) => {}
            Token::Byte(byte) => out.extend_from_slice(format!("\\'{byte:02x}").as_bytes()),
            Token::Symbol(symbol @ (b'\\' | b'{' | b'}' | b'~' | b'-' | b'_')) => {
                out.extend_from_slice(&[b'\\', symbol]);
            }
            // A backslash before a line end is a paragraph end.
            Token::Symbol(b'\n' | b'\r') => word_out(out, "par", None),
            Token::Symbol(_) => {}
            Token::Text(text) => text_out(out, text),
        }
    }
}

/// The guest's RTF, rewritten: text, the formatting of `KEPT` and web or mail links, and nothing
/// else. `None` when it is no RTF document or cannot be read to its end.
pub fn rewrite(rtf: &[u8]) -> Option<Vec<u8>> {
    if !rtf.starts_with(b"{\\rtf") {
        return None;
    }
    let mut reader = Reader { data: rtf, at: 1 };
    let mut out = Vec::with_capacity(rtf.len().min(1 << 20));
    out.push(b'{');
    // What follows the document's closing brace is not looked at.
    body(&mut reader, &mut out, 1).ok()?;
    out.starts_with(b"{\\rtf").then_some(out)
}

/// The most RTF a rich item carries, before and after rewriting.
pub const MOST_RTF: usize = 4 << 20;

/// A rich item as it crosses: the plain text, one NUL, the RTF. Returns the text, and the RTF
/// rewritten when it can be and still fits (a raw byte grows to four when written out).
pub fn split(item: &[u8]) -> Option<(&str, Option<Vec<u8>>)> {
    let nul = item.iter().position(|&byte| byte == 0)?;
    let text = std::str::from_utf8(&item[..nul]).ok()?;
    let rtf = &item[nul + 1..];
    let rewritten = || rewrite(rtf).filter(|rtf| rtf.len() <= MOST_RTF);
    crate::passes(text).then(|| (text, (rtf.len() <= MOST_RTF).then(rewritten).flatten()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(rtf: &str) -> String {
        String::from_utf8(rewrite(rtf.as_bytes()).expect("a document")).unwrap()
    }

    /// Every control word of `rtf`, for holding an output against the list.
    fn control_words(rtf: &str) -> Vec<String> {
        let mut reader = Reader { data: rtf.as_bytes(), at: 0 };
        let mut words = Vec::new();
        while let Ok(Some(token)) = reader.next() {
            if let Token::Word(word, _) = token {
                words.push(word.to_string());
            }
        }
        words
    }

    #[test]
    fn what_an_editor_writes_keeps_its_text_and_formatting() {
        let cocoa = concat!(
            "{\\rtf1\\ansi\\ansicpg1252\\cocoartf2761\n",
            "{\\fonttbl\\f0\\fswiss\\fcharset0 Helvetica;}\n",
            "{\\colortbl;\\red255\\green255\\blue255;}\n{\\*\\expandedcolortbl;;}\n",
            "\\pard\\tx720\\pardirnatural\\partightenfactor0\n\n",
            "\\f0\\fs24 \\cf0 Gr\\'fc\\'dfe \\b fett\\b0  und \\u8364 ? \\{so\\}\\\n",
            "zweite Zeile}"
        );
        assert_eq!(
            rewritten(cocoa),
            concat!(
                "{\\rtf1 \\ansi \\ansicpg1252 \\cocoartf2761 \n",
                "{\\fonttbl \\f0 \\fswiss \\fcharset0 Helvetica;}\n",
                "{\\colortbl ;\\red255 \\green255 \\blue255 ;}\n\n",
                "\\pard \\tx720 \\pardirnatural \\partightenfactor0 \n\n",
                "\\f0 \\fs24 \\cf0 Gr\\'fc\\'dfe \\b fett\\b0  und \\u8364 ? \\{so\\}\\par ",
                "zweite Zeile}"
            )
        );
        // A second pass changes nothing: the output is a document of the same kind.
        assert_eq!(rewritten(&rewritten(cocoa)), rewritten(cocoa));
    }

    #[test]
    fn links_pass_only_to_web_and_mail_addresses_and_are_written_afresh() {
        let field = |instruction: &str| {
            format!(
                "{{\\rtf1 a {{\\field\\flddirty{{\\*\\fldinst {instruction}}}{{\\fldrslt {{\\ul here}}}}}} b}}"
            )
        };
        assert_eq!(
            rewritten(&field("HYPERLINK \"https://example.org/a?b=1\"")),
            "{\\rtf1 a {\\field{\\*\\fldinst{HYPERLINK \"https://example.org/a?b=1\"}}{\\fldrslt {{\\ul here}}}} b}"
        );
        for instruction in [
            "HYPERLINK \"file:///Users/Shared/run.command\"",
            "HYPERLINK \"smb://host/share\"",
            "HYPERLINK \"x-apple.systempreferences:com.apple.preference\"",
            "HYPERLINK \"javascript:alert(1)\"",
            "HYPERLINK \"https://example.org/\" \\\\l \"anchor\"",
            "HYPERLINK \"https://example.org/\\'22\"",
            "INCLUDEPICTURE \"https://example.org/track.png\" \\\\d",
            "{\\field{\\*\\fldinst HYPERLINK \"https://inner.example\"}}HYPERLINK \"file:///x\"",
            "HYPERLINK \"https:\"",
        ] {
            let out = rewritten(&field(instruction));
            assert_eq!(out, "{\\rtf1 a {{\\ul here}} b}", "{instruction}");
        }
        // The instruction written without the star, as some editors do.
        let plain = "{\\rtf1 {\\field{\\fldinst HYPERLINK \"file:///etc/hosts\"}{\\fldrslt x}}}";
        assert_eq!(rewritten(plain), "{\\rtf1 {x}}");
    }

    #[test]
    fn pictures_objects_templates_and_skippable_groups_are_left_out_whole() {
        let hostile = concat!(
            "{\\rtf1\\ansi{\\*\\template https://example.org/t.dotm}",
            "{\\info{\\author A}{\\*\\company C}}{\\stylesheet{\\s0 Normal;}}",
            "vor {\\pict\\pngblip\\picw1\\pich1 89504e470d0a1a0a}",
            "{\\object\\objemb\\objw1{\\*\\objclass Package}{\\*\\objdata 0105000002000000}{\\result R}}",
            "{\\*\\datastore 0105}{\\shp{\\*\\shpinst{\\sp{\\sn pib}{\\sv {\\pict\\jpegblip ffd8}}}}}",
            "{\\v versteckt}\\objupdate\\pict nach}"
        );
        let out = rewritten(hostile);
        assert_eq!(out, "{\\rtf1 \\ansi vor {versteckt}nach}");
        for word in control_words(&out) {
            assert!(KEPT.contains(&word.as_str()), "{word} passed");
        }
    }

    #[test]
    fn no_control_word_outside_the_list_survives_any_position() {
        // Words a reader acts on, at the start of a group, in its middle and after text.
        let mut sample = String::from("{\\rtf1 ");
        for word in ["pict", "object", "objdata", "bin0", "field", "fldinst", "template", "datafield", "v"] {
            sample.push_str(&format!("{{\\{word} x}}a\\{word} b{{c\\{word} d}}"));
        }
        sample.push('}');
        // `\bin` is the one word that ends the reading.
        assert!(rewrite(sample.as_bytes()).is_none());
        let out = rewritten(&sample.replace("bin0", "binx"));
        for word in control_words(&out) {
            assert!(KEPT.contains(&word.as_str()), "{word} passed");
        }
        assert!(!out.contains("\\*"));
    }

    #[test]
    fn what_cannot_be_read_to_its_end_is_refused() {
        let deep = format!("{{\\rtf1 {}x{}}}", "{".repeat(DEEPEST + 1), "}".repeat(DEEPEST + 1));
        let deep_in_a_skipped_group = format!("{{\\rtf1 {{\\*\\x {}}}}}", "{".repeat(5000));
        for bad in [
            "",
            "plain",
            "{\\rt",
            "{\\rtf1 open",
            "{\\rtf1 {\\b never closed}",
            "{\\rtf1 \\'zz}",
            "{\\rtf1 \\'4",
            "{\\rtf1 \\bin4 ab}}}",
            "{\\rtf1 \\fs123456789012 x}",
            "{\\rtf1 \\u- x}",
            "{\\rtf1 \\",
            deep.as_str(),
            deep_in_a_skipped_group.as_str(),
        ] {
            assert!(rewrite(bad.as_bytes()).is_none(), "{bad:.40}");
        }
        let longest = format!("{{\\rtf1 \\{} x}}", "a".repeat(33));
        assert!(rewrite(longest.as_bytes()).is_none());
        // At the limit of nesting, and with bytes after the document's end, it is read.
        let nested = format!("{{\\rtf1 {}x{}}}", "{".repeat(DEEPEST - 1), "}".repeat(DEEPEST - 1));
        assert!(rewrite(nested.as_bytes()).is_some());
        assert_eq!(rewritten("{\\rtf1 x}{\\pict trailing"), "{\\rtf1 x}");
    }

    #[test]
    fn raw_bytes_and_control_characters_do_not_pass_as_they_are() {
        let out = rewrite(b"{\\rtf1 a\x00\x07\x1bb\xfc\xffc}").unwrap();
        assert_eq!(out, b"{\\rtf1 ab\\'fc\\'ffc}");
    }

    #[test]
    fn a_rich_item_gives_its_text_and_the_rewritten_document_or_the_text_alone() {
        let (text, rtf) = split(b"Hi\0{\\rtf1 {\\pict 00}Hi}").unwrap();
        assert_eq!((text, rtf.as_deref()), ("Hi", Some(&b"{\\rtf1 Hi}"[..])));
        let (text, rtf) = split(b"Hi\0{\\rtf1 \\bin1 x}").unwrap();
        assert_eq!((text, rtf), ("Hi", None));
        let grown = [b"Hi\0{\\rtf1 ".to_vec(), vec![0xfc; MOST_RTF / 3], b"}".to_vec()].concat();
        assert_eq!(split(&grown).unwrap(), ("Hi", None));
        assert!(split(b"no separator").is_none());
        assert!(split(b"\0{\\rtf1 x}").is_none());
        assert!(split(b"\xff\0{\\rtf1 x}").is_none());
    }
}
