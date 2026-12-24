# By what the firmware and the TPM's library were built: one hash over the files that have a say in it. Each build
# writes its own into its built-from.txt, as "Built by: HASH", so that a release takes no build of older ones. A build
# script takes this in with
#   . (Join-Path $PSScriptRoot '..\recipe.ps1')

# Over $Names in $Folder: each file's hash and name, and the hash of that list. Git may have changed the ends of the
# lines, so they don't count.
function Get-RecipeOf([string]$Folder, [string[]]$Names) {
    [Array]::Sort($Names, [StringComparer]::Ordinal)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    $hash = { param($Text) [System.BitConverter]::ToString($sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($Text))).Replace('-', '').ToLowerInvariant() }
    $lines = foreach ($name in $Names) { "$(& $hash ([System.IO.File]::ReadAllText((Join-Path $Folder $name)).Replace("`r", '')))  $name" }
    & $hash ($lines -join "`n")
}

# The firmware's: its build script, and the tool that puts Secure Boot's keys into the variables.
function Get-FirmwareRecipe {
    $folder = Join-Path $PSScriptRoot 'firmware'
    $tool = Get-ChildItem -File -LiteralPath (Join-Path $folder 'src') -Filter *.rs | Where-Object Name -ne 'tests.rs'
    Get-RecipeOf $folder (@('build.ps1') + @($tool | ForEach-Object { "src/$($_.Name)" }))
}

# The TPM's, as windows\tpm\build.ps1 and windows\tpm\recipe.rs work it out themselves.
function Get-TpmRecipe {
    $folder = Join-Path $PSScriptRoot 'tpm'
    $patches = Get-ChildItem -LiteralPath (Join-Path $folder 'patches') | ForEach-Object { "patches/$($_.Name)" }
    Get-RecipeOf $folder (@('../edk2.ps1', 'build.ps1', 'layout.c') + @($patches))
}
