$ErrorActionPreference = 'Stop'
$root = Join-Path $env:LOCALAPPDATA 'Reloc'
cargo install --locked --force --path $PSScriptRoot --root $root
if ($LASTEXITCODE -ne 0) { throw 'Reloc build failed.' }
$exe = Join-Path $root 'bin\reloc.exe'
$bin = Split-Path -Parent $exe
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $bin) {
    $newPath = (@($userPath, $bin) | Where-Object { $_ }) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
}
if (($env:Path -split ';') -notcontains $bin) { $env:Path += ";$bin" }
$menu = [Environment]::GetFolderPath('Programs')
$link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $menu 'Reloc.lnk'))
$link.TargetPath = $exe
$link.Description = 'Reloc - YouTube Music terminal player'
$link.Save()
Write-Host "Installed: Start > Reloc`nNew terminal: reloc ($exe)"
