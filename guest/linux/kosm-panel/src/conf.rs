//! `/etc/guesthouse/graphics.conf` as `libvulkan_route.so` reads it
//! (`guest/drivers/linux-pvg/package/mesa-pkg/route.c`): `KEY = kosm|software` lines, the text after
//! `#` a comment, `pvg` meaning `kosm`. Each rule keeps the comment lines above it, and a line route.c
//! passes over is kept as a comment, so a save changes nothing a program reads but what was changed.

/// Where a program's Vulkan goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Kosm,
    Software,
}

impl Route {
    pub const ALL: [Route; 2] = [Route::Kosm, Route::Software];

    /// The word in the file.
    pub fn word(self) -> &'static str {
        match self {
            Route::Kosm => "kosm",
            Route::Software => "software",
        }
    }

    /// What a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Route::Kosm => "Kosmodrom (the Mac's GPU)",
            Route::Software => "Software (no GPU)",
        }
    }

    /// The same in one word, where a row has little room.
    pub fn short_label(self) -> &'static str {
        match self {
            Route::Kosm => "Kosmodrom",
            Route::Software => "Software",
        }
    }

    /// route.c's `route_of`: `pvg` is an older file's word for `kosm`.
    fn of(word: &str) -> Option<Route> {
        match word {
            "kosm" | "pvg" => Some(Route::Kosm),
            "software" => Some(Route::Software),
            _ => None,
        }
    }
}

/// One `KEY = ROUTE` line, with the lines above it that are not rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub key: String,
    pub route: Route,
    pub lead: Vec<String>,
}

/// The file: the line for every program not named, the programs' own lines in their order, and what
/// stands after the last rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conf {
    pub default: Rule,
    pub rules: Vec<Rule>,
    pub tail: Vec<String>,
}

pub const DEFAULT: &str = "default";

/// route.c's `trim`: spaces and tabs (a line's `\r` and `\n` are gone already).
fn trim(text: &str) -> &str {
    text.trim_matches([' ', '\t'])
}

fn is_control(c: char) -> bool {
    (c as u32) < 32 && c != '\t'
}

impl Conf {
    /// The file's text. With no `default` line it is `kosm`, as in route.c; of several the last one
    /// counts there, so it does here, and they become the one line a save writes.
    pub fn parse(text: &str) -> Conf {
        let mut default: Option<Rule> = None;
        let mut rules = Vec::new();
        let mut lead = Vec::new();
        for line in text.lines() {
            let body = line.split('#').next().unwrap_or_default();
            if let Some((key, value)) = body.split_once('=')
                && let (key, Some(route)) = (trim(key), Route::of(trim(value)))
                && !key.is_empty()
            {
                match (&mut default, key == DEFAULT) {
                    (Some(default), true) => default.route = route,
                    (None, true) => {
                        default = Some(Rule { key: key.to_owned(), route, lead: std::mem::take(&mut lead) });
                    }
                    (_, false) => {
                        rules.push(Rule { key: key.to_owned(), route, lead: std::mem::take(&mut lead) });
                    }
                }
                continue;
            }
            // Not a rule: kept as it is when it is empty or a comment, and as a comment when it is
            // something route.c passes over, less the control characters no line may have.
            if !trim(body).is_empty() || line.chars().any(is_control) {
                let kept: String = line.chars().filter(|c| !is_control(*c)).collect();
                lead.push(format!("# {kept}"));
            } else {
                lead.push(line.to_owned());
            }
        }
        let default =
            default.unwrap_or_else(|| Rule { key: DEFAULT.to_owned(), route: Route::Kosm, lead: Vec::new() });
        Conf { default, rules, tail: lead }
    }

    /// The file's text again: the default's line first, then each program's, each under its comments.
    pub fn text(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for rule in std::iter::once(&self.default).chain(&self.rules) {
            lines.extend(rule.lead.iter().cloned());
            lines.push(format!("{} = {}", rule.key, rule.route.word()));
        }
        lines.extend(self.tail.iter().cloned());
        lines.join("\n") + "\n"
    }
}

/// Why `key` can't name a program in the file, if it can't.
pub fn pattern_problem(key: &str) -> Option<String> {
    if key.is_empty() {
        return Some("a program's name or path is empty".to_owned());
    }
    if key == DEFAULT {
        return Some("default is the line for every other program, above".to_owned());
    }
    if key.contains(['=', '#']) || key.chars().any(|c| (c as u32) < 32) {
        return Some(format!("{key:?}: a name may not hold = or #"));
    }
    if key.len() > 900 {
        return Some("the name is too long".to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(key: &str, route: Route, lead: &[&str]) -> Rule {
        Rule { key: key.to_owned(), route, lead: lead.iter().map(|l| (*l).to_owned()).collect() }
    }

    #[test]
    fn the_packages_file_is_read_and_written_back_as_it_is() {
        let text = include_str!("../../../drivers/linux-pvg/package/mesa-pkg/graphics.conf");
        let conf = Conf::parse(text);
        assert_eq!(conf.default.route, Route::Kosm);
        assert!(conf.rules.is_empty());
        assert_eq!(conf.text(), text);
    }

    #[test]
    fn rules_keep_their_comments_and_their_order() {
        let text = "# the file\ndefault = software # the Mac's\n\n# a cube\nvkcube=kosm\n \
                    /home/*/tools/* \t=\tsoftware\n# the end\n";
        let conf = Conf::parse(text);
        assert_eq!(conf.default, rule("default", Route::Software, &["# the file"]));
        assert_eq!(
            conf.rules,
            [rule("vkcube", Route::Kosm, &["", "# a cube"]), rule("/home/*/tools/*", Route::Software, &[]),]
        );
        assert_eq!(conf.tail, ["# the end"]);
        assert_eq!(
            conf.text(),
            "# the file\ndefault = software\n\n# a cube\nvkcube = kosm\n/home/*/tools/* = software\n# the end\n"
        );
    }

    #[test]
    fn pvg_means_kosm_and_the_default_goes_first() {
        let conf = Conf::parse("cs2 = pvg\r\ndefault = pvg\r\n");
        assert_eq!(conf.default.route, Route::Kosm);
        assert_eq!(conf.text(), "default = kosm\ncs2 = kosm\n");
    }

    #[test]
    fn the_last_default_counts_as_in_route_c() {
        let conf = Conf::parse("default = kosm\n# later\ndefault = software\nvkcube = kosm\n");
        assert_eq!(conf.default.route, Route::Software);
        assert_eq!(conf.text(), "default = software\n# later\nvkcube = kosm\n");
    }

    #[test]
    fn a_line_route_c_passes_over_becomes_a_comment() {
        let conf = Conf::parse("vkcube = fast\n= kosm\njust words\nx = kosm = software\n\u{1}\n");
        assert_eq!(conf.default, rule("default", Route::Kosm, &[]));
        assert!(conf.rules.is_empty());
        assert_eq!(conf.tail, ["# vkcube = fast", "# = kosm", "# just words", "# x = kosm = software", "# "]);
        // And what is written is all comments and rules, which the root half takes.
        assert_eq!(
            conf.text().lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(),
            ["default = kosm"]
        );
    }

    #[test]
    fn no_file_is_the_default_alone() {
        assert_eq!(Conf::parse("").text(), "default = kosm\n");
    }

    #[test]
    fn names_the_file_cannot_hold_are_refused() {
        assert!(pattern_problem("vkcube").is_none());
        assert!(pattern_problem("/home/*/tools/*").is_none());
        assert!(pattern_problem("").is_some());
        assert!(pattern_problem("default").is_some());
        assert!(pattern_problem("a=b").is_some());
        assert!(pattern_problem("a#b").is_some());
        assert!(pattern_problem("a\tb").is_some());
        assert!(pattern_problem(&"x".repeat(901)).is_some());
    }
}
