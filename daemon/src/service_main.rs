// SPDX-License-Identifier: GPL-3.0-only
#![windows_subsystem = "windows"]
use anyhow::{Result, ensure};
use std::os::windows::process::CommandExt;

// This is only executed after explicit UAC confirmation. Nothing in the boot
// path uses PowerShell or the user's working directory.
const SETUP: &str = r#"
$ErrorActionPreference='Stop'
$identity=[Security.Principal.WindowsIdentity]::GetCurrent()
if (!([Security.Principal.WindowsPrincipal]$identity).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {throw 'admin required'}
$base=[Environment]::GetFolderPath('ProgramFiles')
$root=[IO.Path]::Combine($base,'AstraClashTun')
$state=[IO.Path]::Combine($root,'state')
$bin=[IO.Path]::Combine($root,'astraclash-service.exe')
$core=[IO.Path]::Combine($root,'mihomo.exe')
$owner=[IO.Path]::Combine($root,'owner.sid')
$svc='AstraClashTun'
$command='"'+$bin+'"'
$sc=[IO.Path]::Combine([Environment]::SystemDirectory,'sc.exe')
function Invoke-ServiceControl {
    & $sc @args | Out-Null
    if ($LASTEXITCODE -ne 0) {throw 'SCM failure'}
}
function Remove-InstallationFiles {
    foreach ($path in @($bin,$core,$owner)) { [IO.File]::Delete($path) }
    if ([IO.Directory]::Exists($state)) {
        foreach ($file in @('boot.dpapi','boot.new','cache.db','cache.db-shm','cache.db-wal')) {
            [IO.File]::Delete([IO.Path]::Combine($state,$file))
        }
        if ([IO.Directory]::GetFileSystemEntries($state).Count -eq 0) { [IO.Directory]::Delete($state) }
    }
    if ([IO.Directory]::GetFileSystemEntries($root).Count -eq 0) { [IO.Directory]::Delete($root) }
}
if ($env:ASTRA_OP -eq 'install') {
    if ((Test-Path -LiteralPath $root) -or (Get-Service -Name $svc -ErrorAction SilentlyContinue)) {throw 'already installed'}
    $acl=New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetSecurityDescriptorSddlForm('D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)')
    $null=[IO.Directory]::CreateDirectory($root,$acl)
    $created=$false
    try {
        $null=[IO.Directory]::CreateDirectory($state)
        [IO.File]::Copy($env:ASTRA_SOURCE,$bin,$false)
        [IO.File]::Copy([IO.Path]::Combine([IO.Path]::GetDirectoryName($env:ASTRA_SOURCE),'mihomo.exe'),$core,$false)
        if ((Get-FileHash -LiteralPath $core -Algorithm SHA256).Hash -ne '91252A65F22B21FE9185872F38B58E793C994BD2A3749DF2327612C827EEF292') {throw 'unexpected core build'}
        [IO.File]::WriteAllText($owner,$identity.User.Value,[Text.Encoding]::ASCII)
        $null=New-Service -Name $svc -DisplayName 'AstraClash TUN' -BinaryPathName $command -StartupType Automatic -DependsOn 'Tcpip'
        $created=$true
        Invoke-ServiceControl failure $svc reset= 86400 actions= restart/2000/restart/5000/restart/15000
        Start-Service -Name $svc
    } catch {
        if ($created) {
            Stop-Service -Name $svc -ErrorAction SilentlyContinue
            Invoke-ServiceControl delete $svc
        }
        Remove-InstallationFiles
        throw
    }
} else {
    $registered=[Microsoft.Win32.Registry]::LocalMachine.OpenSubKey(('SYSTEM\CurrentControlSet\Services\'+$svc))
    if (!$registered -or $registered.GetValue('ImagePath') -ne $command) {throw 'different installation'}
    $registered.Close()
    foreach ($dir in @($root,$state)) {
        if ([IO.File]::GetAttributes($dir) -band [IO.FileAttributes]::ReparsePoint) {throw 'invalid folder'}
    }
    if ($env:ASTRA_OP -eq 'remove') {
        Stop-Service -Name $svc
        Invoke-ServiceControl delete $svc
        Remove-InstallationFiles
    } elseif ($env:ASTRA_OP -eq 'start') {
        Start-Service -Name $svc
    }
}
"#;
fn main() -> Result<()> {
    let Some(op) = std::env::args().nth(1) else {
        return daemon::service::dispatch();
    };
    ensure!(
        matches!(op.as_str(), "install" | "remove" | "start"),
        "unknown action"
    );
    let system = std::path::PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("system folder"))?,
    )
    .join("System32");
    let status = std::process::Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .current_dir(&system)
        .env("ASTRA_SOURCE", std::env::current_exe()?)
        .env("ASTRA_OP", op)
        .args(["-NoProfile", "-NonInteractive", "-Command", SETUP])
        .creation_flags(0x08000000)
        .status()?;
    ensure!(status.success(), "service setup failed");
    Ok(())
}
