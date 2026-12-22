// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Command-line argument parsing for `guesthouse-screen`.

#[derive(Debug, Clone, PartialEq)]
pub struct ScreenArgs {
    pub machine: String,
    pub print_stats: bool,
    pub present_jsonl: bool,
    pub quit_after_secs: Option<f64>,
}

pub fn parse_args<I>(args: I) -> Result<ScreenArgs, String>
where
    I: IntoIterator,
    I::Item: Into<String>,
{
    let items: Vec<String> = args.into_iter().map(Into::into).collect();
    let mut machine: Option<String> = None;
    let mut print_stats = false;
    let mut present_jsonl = false;
    let mut quit_after_secs: Option<f64> = None;

    let mut i = 1;
    while i < items.len() {
        let arg = &items[i];
        match arg.as_str() {
            "--print-stats" => print_stats = true,
            "--present-jsonl" => present_jsonl = true,
            "--machine" => {
                i += 1;
                if i >= items.len() {
                    return Err("missing value after --machine".into());
                }
                machine = Some(items[i].clone());
            }
            "--quit-after" => {
                i += 1;
                if i >= items.len() {
                    return Err("missing value after --quit-after".into());
                }
                let secs: f64 =
                    items[i].parse().map_err(|_| format!("invalid --quit-after value: {}", items[i]))?;
                quit_after_secs = Some(secs);
            }
            other if other.starts_with("--") => {}
            positional => {
                if machine.is_none() {
                    machine = Some(positional.to_string());
                }
            }
        }
        i += 1;
    }

    let machine = machine.filter(|s| !s.is_empty()).ok_or_else(|| {
        "usage: guesthouse-screen --machine <id> [--print-stats] [--present-jsonl] [--quit-after SECONDS]"
            .to_string()
    })?;
    Ok(ScreenArgs { machine, print_stats, present_jsonl, quit_after_secs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_named_and_positional_machine_with_flags() {
        let parsed =
            parse_args(["guesthouse-screen", "--machine", "win11", "--print-stats", "--quit-after", "3.5"])
                .unwrap();
        assert_eq!(parsed.machine, "win11");
        assert!(parsed.print_stats);
        assert_eq!(parsed.quit_after_secs, Some(3.5));

        let pos = parse_args(["guesthouse-screen", "lab-vm"]).unwrap();
        assert_eq!(pos.machine, "lab-vm");
        assert!(!pos.print_stats);
        assert_eq!(pos.quit_after_secs, None);
    }

    #[test]
    fn rejects_missing_machine() {
        assert!(parse_args(["guesthouse-screen", "--print-stats"]).is_err());
    }
}
