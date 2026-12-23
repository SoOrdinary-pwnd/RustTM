//! The island and dock right after signing in.
//!
//! Windows starts the programs of the `Run` key late and one after another: with many of them
//! the companion can be half a minute behind the desktop. A task with a sign-in trigger starts
//! at once. Setup creates it (tasks with that trigger need administrator permission), but it
//! runs with the user's normal rights.
//!
//! The `Run` entry stays: it is the switch ("Start the island and dock with Windows", or the
//! Startup apps page) that [`crate::companion::at_sign_in`] looks at, and it starts the
//! companion when the task is missing. Whichever comes second finds it running and ends.

use super::admin_task::{delete_task, register, task_exists, user, xml_escape};

pub const TASK_NAME: &str = r"\RustTM\RustTM (Sign-in)";
/// Added to `--background` by the task.
pub const FLAG: &str = "--at-sign-in";

pub fn exists() -> bool {
    task_exists(TASK_NAME)
}

/// Create or update the task for this exe. Needs administrator rights.
pub fn create() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    register(TASK_NAME, &xml(&user()?, &exe.display().to_string()))
}

/// Remove the task. Needs administrator rights. Fine if it isn't there.
pub fn delete() -> Result<(), String> {
    if exists() { delete_task(TASK_NAME) } else { Ok(()) }
}

fn xml(user: &str, exe: &str) -> String {
    let dir = std::path::Path::new(exe).parent().map(|d| d.display().to_string()).unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Shows RustTM's Dynamic Island and dock right after you sign in, if "Start the island and dock with Windows" is on. Removed when you uninstall RustTM.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{exe}"</Command>
      <Arguments>--background {FLAG}</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user),
        exe = xml_escape(exe),
        dir = xml_escape(&dir),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_as_the_user_without_extra_rights() {
        let x = xml(r"PC\A&B", r"C:\Apps\RustTM\rusttm.exe");
        assert!(x.contains(r#"<Command>"C:\Apps\RustTM\rusttm.exe"</Command>"#));
        assert!(x.contains("<Arguments>--background --at-sign-in</Arguments>"));
        assert!(x.contains(r"<WorkingDirectory>C:\Apps\RustTM</WorkingDirectory>"));
        assert_eq!(x.matches(r"<UserId>PC\A&amp;B</UserId>").count(), 2);
        assert!(x.contains("LeastPrivilege") && !x.contains("HighestAvailable"));
    }
}
