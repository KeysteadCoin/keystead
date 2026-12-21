# Writes testnet/latest.json (Tauri's update manifest) for one signed
# installer and copies the installer and its .sig into the site folder kept
# outside the repo (tools/updates-site/README.md, ADR 0100). Reads only the
# installer's public signature: no key is needed or touched here.
#
#   powershell -File tools\updates-site\make-latest-json.ps1 `
#     -Installer <target>\release\bundle\nsis\Keystead_0.1.1_x64-setup.exe `
#     -Notes "Fixes: a sync problem" -Site <releases>\updates-site
param(
    [Parameter(Mandatory = $true)][string]$Installer,
    [Parameter(Mandatory = $true)][string]$Site,
    [string]$Notes = "",
    [string]$Network = "testnet"
)
$ErrorActionPreference = "Stop"

$name = Split-Path $Installer -Leaf
if ($name -notmatch '^Keystead_(\d+\.\d+\.\d+)_x64-setup\.exe$') {
    throw "Expected an installer named Keystead_<version>_x64-setup.exe, not $name."
}
$version = $Matches[1]
$sig = "$Installer.sig"
if (-not (Test-Path $sig)) {
    throw "No ${sig}: build with the release key and createUpdaterArtifacts (ADR 0100)."
}

# One version everywhere: Tauri's updater compares against tauri.conf.json.
$conf = Join-Path $PSScriptRoot "..\..\apps\wallet\src-tauri\tauri.conf.json"
$appVersion = (Get-Content $conf -Raw | ConvertFrom-Json).version
if ($appVersion -ne $version) {
    throw "The installer is $version but tauri.conf.json says $appVersion."
}

# The app shows release notes as plain text and drops any with a link or an
# address; refuse them here rather than publish notes nobody sees.
if ($Notes -match '(?i)https?:|www\.|\b[a-z0-9-]+\.(com|org|net|io|app|xyz)\b|\b(t?kstd1|bc1|ltc1|tb1)[a-z0-9]{10,}|0x[0-9a-f]{20,}') {
    throw "Release notes must not hold a link or an address."
}

$signature = (Get-Content $sig -Raw).Trim()
$decoded = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($signature))
$trusted = ($decoded -split "`n" | Where-Object { $_ -like "trusted comment:*" }) -join ""
Write-Host "Signature's $trusted"
Write-Host "Check it names version $version before uploading."

$dir = Join-Path $Site $Network
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item $Installer (Join-Path $dir $name) -Force
Copy-Item $sig (Join-Path $dir "$name.sig") -Force

$manifest = [ordered]@{
    version   = $version
    notes     = $Notes
    pub_date  = (Get-Date).ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ssZ")
    platforms = [ordered]@{
        "windows-x86_64" = [ordered]@{
            signature = $signature
            url       = "https://updates.keysteadcoin.com/$Network/$name"
        }
    }
}
# UTF-8 without a byte-order mark: Windows PowerShell's own UTF-8 adds one,
# which JSON readers may refuse.
$json = $manifest | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText((Join-Path $dir "latest.json"), $json, (New-Object Text.UTF8Encoding $false))
Write-Host "Wrote $(Join-Path $dir 'latest.json') for $version. Upload the whole $Site folder."
