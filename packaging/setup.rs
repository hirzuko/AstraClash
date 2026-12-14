// SPDX-License-Identifier: GPL-3.0-only
#![windows_subsystem = "windows"]
use std::{
    env, fs,
    io::{self, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};
#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxW(hwnd: usize, text: *const u16, caption: *const u16, flags: u32) -> i32;
}
fn message(text: &str, flags: u32) -> i32 {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    unsafe { MessageBoxW(0, wide(text).as_ptr(), wide("AstraClash").as_ptr(), flags) }
}
macro_rules! files {
    ($($name:literal),*) => {&[$(($name,include_bytes!(concat!(env!("ASTRA_PACKAGE"),"/",$name)) as &[u8])),*]};
}
const FILES: &[(&str, &[u8])] = files!(
    "astraclash.exe",
    "astraclash-tray.exe",
    "astraclash-service.exe",
    "astraclashd.exe",
    "astraclashctl.exe",
    "mihomo.exe",
    "LICENSE",
    "README.md"
);

fn extract(path: &Path) -> io::Result<()> {
    fs::create_dir(path)?;
    for (name, data) in FILES {
        fs::File::create_new(path.join(name))?.write_all(data)?;
    }
    Ok(())
}
fn install() -> io::Result<()> {
    let parent =
        PathBuf::from(env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?).join("Programs");
    let dir = parent.join("AstraClash");
    if dir.exists() {
        message(
            "Папка Programs\\AstraClash уже существует. Установка отменена, файлы не изменены.",
            48,
        );
        return Ok(());
    }
    if message(
        &format!(
            "Установить AstraClash для текущего пользователя?\n\n{}\n\nБудут созданы ярлыки на рабочем столе и в меню «Пуск». Служба TUN и автозапуск настраиваются отдельно.",
            dir.display()
        ),
        0x24,
    ) != 6
    {
        return Ok(());
    }
    fs::create_dir_all(&parent)?;
    let staging = parent.join(format!("AstraClash-{}.tmp", std::process::id()));
    extract(&staging)?;
    fs::rename(staging, &dir)?;
    let status = Command::new(
        PathBuf::from(env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    )
    .creation_flags(0x08000000)
    .env("ASTRA_PROGRAM", &dir)
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        r#"
            $ErrorActionPreference='Stop'
            $shell=New-Object -ComObject WScript.Shell
            foreach($folder in 'Desktop','Programs'){
                $path=Join-Path ($shell.SpecialFolders.Item($folder)) 'AstraClash.lnk'
                if(Test-Path -LiteralPath $path){continue}
                $link=$shell.CreateShortcut($path)
                $link.TargetPath=Join-Path $env:ASTRA_PROGRAM 'astraclash.exe'
                $link.WorkingDirectory=$env:ASTRA_PROGRAM
                $link.Save()
            }
        "#,
    ])
    .status();
    if status.is_ok_and(|s| s.success()) {
        message(
            "AstraClash установлен. Перед запуском закройте предыдущую версию.",
            64,
        );
    } else {
        message(
            &format!(
                "Не удалось создать ярлыки. Запустите {}",
                dir.join("astraclash.exe").display()
            ),
            48,
        );
    }
    Ok(())
}
fn main() {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--extract")) {
        if !args.next().is_some_and(|p| extract(Path::new(&p)).is_ok()) {
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = install() {
        message(&format!("Ошибка установки: {e}"), 16);
        std::process::exit(1);
    }
}
