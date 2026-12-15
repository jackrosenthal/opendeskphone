//! The dialog-info scenario (the dialog-info supplement) and its checks.

use anyhow::Result;
use dpma_tests::harness::{fixtures, Ctx};

use crate::{restart, transcript_dir, Scenario, DIGIUM_UA};

/// What the supplement adds for the restricted caller.
const ANON: &str = "<remote><target uri=\"sip:anonymous@anonymous.invalid\" />";

pub fn run(ctx: &mut Ctx) -> Result<()> {
    restart(ctx)?;
    let version = ctx.inst.release()?;
    let mut s = Scenario::new(&ctx.inst, ctx.verbose);
    let res = scenario(&mut s);
    let path = transcript_dir(&ctx.inst)?.join("dialog-info.txt");
    s.save(&path)?;
    ctx.c.note(format!(
        "transcript in {} (Asterisk {version})",
        path.display()
    ));
    let lines = s.lines();
    let notify: Vec<&String> = lines.iter().filter(|l| l.contains(": NOTIFY ")).collect();
    // On failure, the NOTIFYs and the supplement's log.
    let detail = |ok: bool| {
        if ok {
            return String::new();
        }
        lines
            .iter()
            .filter(|l| {
                l.contains(": NOTIFY ") || l.contains(": SUBSCRIBE ") || l.starts_with("  log: ")
            })
            .map(|l| l.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let ok = notify
        .iter()
        .any(|l| l.starts_with("  line: ") && l.contains(ANON));
    ctx.c.check(
        "dialog-info: a DPMA line's subscriber's NOTIFY supplemented",
        ok,
        detail(ok),
    );
    let other: Vec<&&String> = notify
        .iter()
        .filter(|l| l.starts_with("  other: "))
        .collect();
    let ok = other.iter().any(|l| l.contains("<state>confirmed</state>"))
        && !other.iter().any(|l| l.contains("anonymous.invalid"));
    ctx.c.check(
        "dialog-info: another endpoint's subscriber's NOTIFY not supplemented",
        ok,
        detail(ok),
    );
    res
}

fn scenario(s: &mut Scenario) -> Result<()> {
    s.forget_contacts();
    s.step("dialog-info supplement");
    s.ast("core set debug 3 res_open_dpma", true);
    let uas = s.uas("2002", "pw2002", "Acme Phone 1.0", 16.0, &[2])?;
    fixtures::sleep(1.0);
    let subs = [
        (
            "line",
            s.subscribe("2001", "pw2001", DIGIUM_UA, "2002", 15.0),
        ),
        (
            "other",
            s.subscribe("2006", "pw2006", DIGIUM_UA, "2002", 15.0),
        ),
    ];
    fixtures::sleep(1.5);
    s.out("-- ringing (early), Carol Caller <3003>");
    s.ast(
        "channel originate Local/3002@test-phones application Wait 3",
        false,
    );
    fixtures::sleep(1.5);
    s.ast("hangup request all", true);
    fixtures::sleep(1.5);
    s.out("-- answered (in use), then a restricted call rings (ringing while in use)");
    s.ast(
        "channel originate Local/3002@test-phones application Wait 8",
        false,
    );
    fixtures::sleep(1.5);
    s.ast(
        "channel originate Local/3012@test-phones application Wait 3",
        false,
    );
    fixtures::sleep(2.0);
    s.ast("hangup request all", true);
    for (label, h) in subs {
        s.collect_subscriber(h, label);
    }
    s.collect_uas(uas.join(), "2002", "uas");
    s.log_show();
    s.ast("core set debug 0 res_open_dpma", true);
    Ok(())
}
