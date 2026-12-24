//! `--batch`: the scan's devices on standard output, and with `--install`,
//! one line on standard error for each step of each installation.

use std::sync::{Arc, Mutex};

use anyhow::bail;
use tokio_util::sync::CancellationToken;

use crate::discovery::ScanEvent;
use crate::engine::{Engine, Outcome};
use crate::family::{CredentialCheck, Device, Firmware, Login, PasswordRefused, Progress};

pub async fn run(engine: Engine, install: bool, password: Option<String>) -> anyhow::Result<()> {
    let (targets, notes) = engine.targets()?;
    for n in &notes {
        eprintln!("Scanning {n}");
    }
    let found = Mutex::new(Vec::new());
    let cancel = CancellationToken::new();
    engine
        .scan(targets, &cancel, &|e| {
            if let ScanEvent::Found(d) = e {
                println!("{}", line(&d));
                found.lock().unwrap().push(d);
            }
        })
        .await;
    let devices = found.into_inner().unwrap();
    if devices.is_empty() {
        eprintln!("No devices found.");
        return Ok(());
    }
    for d in &devices {
        if let Some((_, help)) = d.blocked.as_deref().and_then(|b| b.split_once('\n')) {
            eprintln!("{}:\n{help}", d.endpoint);
        }
    }
    if !install {
        return Ok(());
    }

    let engine = Arc::new(engine);
    let mut tasks = Vec::new();
    for device in devices {
        let engine = engine.clone();
        let password = password.clone();
        tasks.push(tokio::spawn(async move {
            let result = install_one(&engine, &device, password).await;
            (device, result)
        }));
    }
    let mut failed = 0;
    for t in tasks {
        let (device, result) = t.await?;
        match result {
            Ok(Outcome::Installed(v)) => eprintln!("{}: installed {v}", device.endpoint),
            Ok(Outcome::Current(v)) => eprintln!("{}: runs {v} already", device.endpoint),
            Ok(Outcome::Unconfirmed(why)) => eprintln!("{}: not confirmed: {why}", device.endpoint),
            Err(e) => {
                failed += 1;
                eprintln!("{}: failed: {e:#}", device.endpoint);
            }
        }
    }
    if failed > 0 {
        bail!("{failed} installation(s) failed");
    }
    Ok(())
}

async fn install_one(
    engine: &Engine,
    device: &Device,
    password: Option<String>,
) -> anyhow::Result<Outcome> {
    let login = match engine.check(device, &Login::Default).await {
        CredentialCheck::Works(_) | CredentialCheck::Unchecked(_) => Login::Default,
        CredentialCheck::Refused => {
            let Some(p) = password.clone() else {
                bail!("the device refuses the default password; give --password");
            };
            let login = Login::Password(p);
            match engine.check(device, &login).await {
                CredentialCheck::Works(_) | CredentialCheck::Unchecked(_) => login,
                CredentialCheck::Refused => bail!("the device refuses the password"),
                CredentialCheck::Unknown(why) => bail!("logging in: {why}"),
            }
        }
        CredentialCheck::Unknown(why) => bail!("logging in: {why}"),
    };
    let name = device.endpoint.clone();
    let last = Mutex::new(String::new());
    let progress = Progress::new(move |step| {
        // A line per stage, per tenth of a stage, and per instruction.
        let text = match (&step.hint, step.fraction) {
            (Some(hint), _) => format!("{}: {hint}", step.stage),
            (None, Some(f)) => {
                format!("{} {}%", step.stage, (f * 10.0).floor() as u32 * 10)
            }
            (None, None) => step.stage,
        };
        let mut last = last.lock().unwrap();
        if *last != text {
            eprintln!("{name}: {text}");
            *last = text;
        }
    });
    let cancel = CancellationToken::new();
    match engine
        .install(device, &login, |_| {}, progress.clone(), cancel.clone())
        .await
    {
        // A family whose check does not log in.
        Err(e) if e.is::<PasswordRefused>() && matches!(login, Login::Default) => {
            let Some(p) = password else {
                bail!("the device refuses the default password; give --password");
            };
            engine
                .install(device, &Login::Password(p), |_| {}, progress, cancel)
                .await
        }
        r => r,
    }
}

fn line(d: &Device) -> String {
    let firmware = match d.firmware {
        Firmware::OpenDeskPhone => "Open Desk Phone",
        Firmware::Stock => "stock",
    };
    let mut s = format!(
        "{}\t{}\t{firmware} {}",
        d.endpoint,
        if d.model.is_empty() { "?" } else { &d.model },
        d.version.as_deref().unwrap_or("?"),
    );
    for extra in [&d.hostname, &d.mac].into_iter().flatten() {
        s.push_str(&format!("\t{extra}"));
    }
    if let Some(why) = d.blocked.as_deref().and_then(|b| b.lines().next()) {
        s.push_str(&format!("\t({why})"));
    }
    if let Some(w) = &d.warning {
        s.push_str(&format!("\t(warning: {w})"));
    }
    s
}
