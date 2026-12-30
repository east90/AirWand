use std::os::windows::process::CommandExt;
use std::process::Command;

const TASK_NAME: &str = "AirWandElevatedAutoStart";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn is_enabled() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn set_enabled(enable: bool) -> bool {
    if enable {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };

        // Create a highest-privilege interactive logon scheduled task so AirWand starts silently
        // at Windows logon with ZERO UAC prompt, even on laptop battery and without the default
        // 72-hour Task Scheduler auto-termination limit.
        let ps_script = concat!(
            "$exe = $env:AIRWAND_EXE_PATH; ",
            "$action = New-ScheduledTaskAction -Execute $exe -Argument '--silent'; ",
            "$trigger = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME; ",
            "$principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest; ",
            "$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries ",
            "-ExecutionTimeLimit (New-TimeSpan -Seconds 0) -MultipleInstances IgnoreNew; ",
            "Register-ScheduledTask -TaskName 'AirWandElevatedAutoStart' ",
            "-Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force | Out-Null"
        );

        let ps_ok = Command::new("powershell.exe")
            .env("AIRWAND_EXE_PATH", exe.as_os_str())
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                ps_script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);

        if ps_ok {
            return true;
        }

        // Fallback to schtasks.exe if PowerShell ScheduledTasks cmdlets are unavailable
        let tr = format!("\"{}\" --silent", exe.display());
        Command::new("schtasks.exe")
            .args([
                "/Create", "/F", "/SC", "ONLOGON", "/RL", "HIGHEST", "/TN", TASK_NAME, "/TR", &tr,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    } else {
        Command::new("schtasks.exe")
            .args(["/Delete", "/F", "/TN", TASK_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
}
