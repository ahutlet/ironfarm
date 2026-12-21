# IronFarm installer for Windows, served by the farm at /install.ps1.
#
#   irm {{server}}/install.ps1 | iex; ironfarm join <key> --server {{server}}; ironfarm service install
#
# Downloads the newest IronFarm from GitHub (checking its SHA-256) into
# %LOCALAPPDATA%\IronFarm and adds that folder to your PATH.
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
if (-not [Environment]::Is64BitOperatingSystem) { throw "IronFarm needs 64-bit Windows." }
$asset = "ironfarm-windows-x86_64.exe"
$base = "https://github.com/ahutlet/ironfarm/releases/latest/download"
$dir = Join-Path $env:LOCALAPPDATA "IronFarm"
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$tmp = Join-Path $dir "ironfarm.download"
Write-Host "Downloading $asset ..."
Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $tmp
$sums = (Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS").Content
$want = ($sums -split "`n" | Where-Object { $_ -match "\s\*?$([regex]::Escape($asset))\s*$" } | ForEach-Object { ($_ -split "\s+")[0] }) | Select-Object -First 1
$got = (Get-FileHash -Algorithm SHA256 $tmp).Hash.ToLower()
if (-not $want -or $want.ToLower() -ne $got) { Remove-Item $tmp; throw "The download's checksum does not match the release; not installing it." }
$exe = Join-Path $dir "ironfarm.exe"
if (Test-Path $exe) { Move-Item -Force $exe "$exe.old" }
Move-Item -Force $tmp $exe
$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (-not ($userPath -split ";" | Where-Object { $_ -eq $dir })) {
  [Environment]::SetEnvironmentVariable("Path", ($userPath.TrimEnd(";") + ";" + $dir), "User")
}
if (-not ($env:Path -split ";" | Where-Object { $_ -eq $dir })) { $env:Path = "$env:Path;$dir" }
Write-Host "Installed $(& $exe --version) in $dir"
