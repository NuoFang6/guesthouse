//! The app's printer script (`linux/app-core/data/printers.ps1`), run for real against a list of queues
//! that stands in for Windows' print service: `Get-Printer`, `Add-Printer`, `Set-Printer` and
//! `Remove-Printer` are functions here that keep the list. What the script says and what is left in the
//! list afterwards are what these tests look at. They don't show that Windows takes an `ipps://`
//! address: only a real Windows does.

use crate::{run, shell};
use std::path::Path;

const URI: &str = "ipps://host.local:631/printers/Desk";
const RECEIPT: &str = "0123456789abcdef0123456789abcdef";
const OTHER: &str = "fedcba9876543210fedcba9876543210";

fn script() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../linux/app-core/data/printers.ps1");
    std::fs::read_to_string(path).unwrap()
}

/// The print service: a list in `$global:Store`. `$global:Fail` names the call that throws, after the
/// queue is made for an add.
const STANDS_IN: &str = r#"
$global:Store = @()
$global:Fail = ''
function Get-Printer { [CmdletBinding()] param() $global:Store }
function Add-Printer {
    [CmdletBinding()] param([string]$IppURL, [string]$Name)
    $global:Store += [pscustomobject]@{ Name = $Name; Comment = 'from the driver'; PortName = 'WSD-1'
        Shared = $false; Published = $false; JobCount = 0 }
    if ($global:Fail -eq 'Add-Printer') { throw 'add failed' }
}
function Set-Printer {
    [CmdletBinding()] param($InputObject, [string]$Comment)
    if ($global:Fail -eq 'Set-Printer') { throw 'set failed' }
    $InputObject.Comment = $Comment
}
function Remove-Printer {
    [CmdletBinding(SupportsShouldProcess)] param($InputObject)
    $global:Store = @($global:Store | Where-Object { -not [object]::ReferenceEquals($_, $InputObject) })
}
function New-Queue($Name, $Comment, $Port) {
    [pscustomobject]@{ Name = $Name; Comment = $Comment; PortName = $Port; Shared = $false; Published = $false; JobCount = 0 }
}
"#;

/// What the script answered, and each queue left as `name|comment`.
fn call(setup: &str, operation: &str, uri: &str, receipt: &str) -> Option<(String, Vec<String>)> {
    let shell = shell()?;
    let said = run(
        shell,
        &format!(
            "{STANDS_IN}\n{setup}\n$answer = & {{\n{}\n}} '{operation}' '{uri}' '{receipt}'\n\
             'answer ' + (($answer | Out-String).Trim() -replace \"`r?`n\", '~')\n\
             $global:Store | ForEach-Object {{ 'store ' + $_.Name + '|' + $_.Comment }}",
            script()
        ),
    );
    assert_eq!(said.code, Some(0), "{said}");
    let lines = said.lines();
    let answer = lines.iter().find_map(|l| l.strip_prefix("answer ")).unwrap().to_owned();
    let store = lines.iter().filter_map(|l| l.strip_prefix("store ")).map(str::to_owned).collect();
    Some((answer, store))
}

fn tag(receipt: &str, uri: &str) -> String {
    format!("Guesthouse IPPS v1|{receipt}|{uri}|WSD-1")
}

fn name(receipt: &str) -> String {
    format!("Desk (Guesthouse {})", &receipt[..8])
}

/// A queue this app made, and one that is not its own.
fn managed() -> String {
    format!(
        "$global:Store = @((New-Queue '{}' '{}' 'WSD-1'), (New-Queue 'Office' 'mine' 'IP_1'))",
        name(RECEIPT),
        tag(RECEIPT, URI)
    )
}

#[test]
fn add_makes_one_tagged_queue_and_leaves_the_others() {
    let Some((answer, store)) =
        call("$global:Store = @(New-Queue 'Office' 'mine' 'IP_1')", "add", URI, RECEIPT)
    else {
        return;
    };
    assert_eq!(answer, "added");
    assert_eq!(store, ["Office|mine".to_owned(), format!("{}|{}", name(RECEIPT), tag(RECEIPT, URI))]);
}

#[test]
fn add_twice_makes_no_second_copy() {
    let Some((answer, store)) = call(&managed(), "add", URI, OTHER) else { return };
    assert_eq!(answer, "changed");
    assert_eq!(store.len(), 2);
}

#[test]
fn list_gives_only_the_queues_it_tagged() {
    let setup = format!(
        "{}\n$global:Store += New-Queue '{}' '{}' 'WSD-9'",
        managed(),
        name(OTHER),
        tag(OTHER, "ipps://host.local:631/printers/Other")
    );
    let Some((answer, _)) = call(&setup, "list", "", "") else { return };
    assert_eq!(answer, format!("queues~{RECEIPT} {URI}"));
    let Some((answer, _)) = call("", "list", "", "") else { return };
    assert_eq!(answer, "queues");
}

#[test]
fn remove_takes_only_the_named_queue() {
    let Some((answer, store)) = call(&managed(), "remove", URI, RECEIPT) else { return };
    assert_eq!(answer, "removed");
    assert_eq!(store, ["Office|mine"]);
    let Some((answer, store)) = call(&managed(), "remove", URI, OTHER) else { return };
    assert_eq!(answer, "changed");
    assert_eq!(store.len(), 2);
}

#[test]
fn remove_refuses_a_queue_with_jobs() {
    let setup = format!("{}\n$global:Store[0].JobCount = 2", managed());
    let Some((answer, store)) = call(&setup, "remove", URI, RECEIPT) else { return };
    assert_eq!(answer, "busy");
    assert_eq!(store.len(), 2);
}

/// The tag fails after Windows made the queue: the app could never list it, so the script takes it out
/// again, by its own name and nothing else, and a retry starts clean.
#[test]
fn a_half_failed_add_leaves_no_untagged_queue() {
    let setup = "$global:Fail = 'Set-Printer'\n$global:Store = @(New-Queue 'Office' 'mine' 'IP_1')";
    let Some((answer, store)) = call(setup, "add", URI, RECEIPT) else { return };
    assert_eq!(answer, "failed");
    assert_eq!(store, ["Office|mine"]);
}

#[test]
fn an_add_that_fails_while_making_the_queue_cleans_up_too() {
    let setup = "$global:Fail = 'Add-Printer'\n$global:Store = @(New-Queue 'Office' 'mine' 'IP_1')";
    let Some((answer, store)) = call(setup, "add", URI, RECEIPT) else { return };
    assert_eq!(answer, "failed");
    assert_eq!(store, ["Office|mine"]);
}

/// A failure before the script made anything must not remove a queue that was already there.
#[test]
fn a_failure_before_the_add_removes_nothing() {
    let broken = "function Get-Printer { [CmdletBinding()] param() throw 'no service' }";
    let Some((answer, store)) = call(&format!("{}\n{broken}", managed()), "add", URI, OTHER) else { return };
    assert_eq!(answer, "failed");
    assert_eq!(store.len(), 2, "{store:?}");
    // A queue of another address stays when this add's own tag fails.
    let setup = format!("{}\n$global:Fail = 'Set-Printer'", managed());
    let other = "ipps://host.local:631/printers/Desk2";
    let Some((answer, store)) = call(&setup, "add", other, OTHER) else { return };
    assert_eq!(answer, "failed");
    assert_eq!(store.len(), 2, "{store:?}");
    assert!(store[0].starts_with(&name(RECEIPT)), "{store:?}");
}
