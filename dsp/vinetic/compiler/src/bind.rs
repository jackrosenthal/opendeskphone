//! The bindings file: registers of functions that do not follow the
//! calling convention.

use crate::mir::{Modes, Reg};
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::collections::HashMap;

/// Where a result arrives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Reg(Reg),
    /// 1 when the condition holds on return, else 0.
    Cond(&'static str),
}

#[derive(Debug, Default)]
pub struct Binding {
    pub address: Option<u32>,
    /// The register of each argument scalar; None leaves the convention.
    pub args: Option<Vec<Reg>>,
    pub ret: Option<Vec<Place>>,
    /// Registers that the function changes though the convention
    /// preserves them.
    pub clobbers: Vec<Reg>,
    /// Registers that the function keeps though the convention lets a
    /// function change them.
    pub preserves: Vec<Reg>,
    /// The data page that a call selects for the callee; the caller
    /// selects page 0 again on return.
    pub page: Option<u16>,
    pub modes: Option<Modes>,
    /// The function may return with `ccfg1` in full mode.
    pub ccfg1_full: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    function: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMore {
    One(String),
    More(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    address: Option<u32>,
    args: Option<Vec<String>>,
    ret: Option<OneOrMore>,
    #[serde(default)]
    clobbers: Vec<String>,
    #[serde(default)]
    preserves: Vec<String>,
    page: Option<u16>,
    modes: Option<String>,
    ecfg_on_return: Option<u8>,
    #[serde(default)]
    ccfg1_full: bool,
}

const CONDS: [(&str, &str); 10] = [
    ("eq", "eq1"),
    ("neq", "neq1"),
    ("lt", "lt1"),
    ("ge", "ge1"),
    ("le", "le1"),
    ("gt", "gt1"),
    ("ltu", "lt1u"),
    ("geu", "ge1u"),
    ("leu", "le1u"),
    ("gtu", "gt1u"),
];

fn reg(text: &str) -> Result<Reg> {
    let digit = |s: &str, max: u8| s.parse::<u8>().ok().filter(|n| s.len() == 1 && *n <= max);
    let found = if let Some(n) = text.strip_prefix("rn").and_then(|s| digit(s, 7)) {
        Some(Reg::Rn(n))
    } else if let Some(n) = text.strip_prefix('r').and_then(|s| digit(s, 7)) {
        Some(Reg::R(n))
    } else if let Some(rest) = text.strip_prefix('a') {
        match rest.strip_suffix('l').or(rest.strip_suffix('h')) {
            Some(n) if rest.ends_with('l') => digit(n, 5).map(Reg::Al),
            Some(n) => digit(n, 5).map(Reg::Ah),
            None => digit(rest, 5).map(Reg::A),
        }
    } else {
        None
    };
    found.ok_or_else(|| {
        anyhow!("unknown register {text:?}; expected a0..a5, a0l..a5h, r0..r7, or rn0..rn7")
    })
}

fn regs(names: &[String], what: &str) -> Result<Vec<Reg>> {
    let regs: Vec<Reg> = names.iter().map(|n| reg(n)).collect::<Result<_>>()?;
    let mut seen = [false; crate::mir::UNITS];
    for (r, name) in regs.iter().zip(names) {
        for u in crate::mir::units(*r) {
            if std::mem::replace(&mut seen[u], true) {
                bail!("{what} name {name} twice");
            }
        }
    }
    Ok(regs)
}

/// Read a bindings file: function name to binding.
pub fn parse(text: &str) -> Result<HashMap<String, Binding>> {
    let file: File = toml::from_str(text)?;
    let mut out = HashMap::new();
    for e in file.function {
        let binding = (|| -> Result<Binding> {
            let mut b = Binding {
                address: e.address,
                page: e.page,
                ccfg1_full: e.ccfg1_full,
                ..Binding::default()
            };
            if let Some(args) = &e.args {
                b.args = Some(regs(args, "args")?);
            }
            if let Some(ret) = &e.ret {
                let names = match ret {
                    OneOrMore::One(name) => std::slice::from_ref(name),
                    OneOrMore::More(names) => names.as_slice(),
                };
                let (conds, in_regs): (Vec<&String>, Vec<&String>) = names
                    .iter()
                    .partition(|n| CONDS.iter().any(|(c, _)| c == n));
                if conds.len() > 1 {
                    bail!("ret names two conditions; one call leaves one set of flags to test");
                }
                let in_regs: Vec<String> = in_regs.into_iter().cloned().collect();
                regs(&in_regs, "ret")?;
                b.ret = Some(
                    names
                        .iter()
                        .map(|n| match CONDS.iter().find(|(c, _)| c == n) {
                            Some((_, cond)) => Ok(Place::Cond(cond)),
                            None => reg(n).map(Place::Reg),
                        })
                        .collect::<Result<_>>()?,
                );
            }
            b.clobbers = regs(&e.clobbers, "clobbers")?;
            b.preserves = regs(&e.preserves, "preserves")?;
            b.modes = match (e.modes.as_deref(), e.ecfg_on_return) {
                (None, None) => None,
                (Some("any"), ecfg_on_return) => Some(Modes { ecfg_on_return }),
                (Some(other), _) => bail!("modes is {other:?}; expected \"any\""),
                (None, Some(_)) => bail!("ecfg_on_return needs modes = \"any\""),
            };
            // The frame register holds the caller's frame over a call, and a
            // function returns with the `r7` of its caller.
            if b.clobbers.contains(&Reg::R(7))
                || b.ret.iter().flatten().any(|p| *p == Place::Reg(Reg::R(7)))
            {
                bail!("the binding changes r7, which holds the caller's frame");
            }
            Ok(b)
        })()
        .with_context(|| format!("binding of {}", e.name))?;
        if out.insert(e.name.clone(), binding).is_some() {
            bail!("two bindings of {}", e.name);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries() {
        let b = parse(
            "[[function]]\nname = \"f\"\naddress = 0xa31a\n\
             args = [\"r0\", \"rn0\", \"a2\", \"a0l\"]\nret = [\"rn4\", \"eq\"]\nclobbers = [\"rn3\"]\n",
        )
        .unwrap();
        let f = &b["f"];
        assert_eq!(f.address, Some(0xa31a));
        assert_eq!(
            f.args.as_deref(),
            Some(&[Reg::R(0), Reg::Rn(0), Reg::A(2), Reg::Al(0)][..])
        );
        assert_eq!(
            f.ret.as_deref(),
            Some(&[Place::Reg(Reg::Rn(4)), Place::Cond("eq1")][..])
        );
        assert_eq!(f.clobbers, [Reg::Rn(3)]);
        let b = parse("[[function]]\nname = \"g\"\nmodes = \"any\"\necfg_on_return = 5\n").unwrap();
        assert_eq!(
            b["g"].modes,
            Some(Modes {
                ecfg_on_return: Some(5)
            })
        );
    }

    #[test]
    fn errors() {
        let err = |body: &str| {
            let text = format!("[[function]]\nname = \"f\"\n{body}\n");
            format!("{:#}", parse(&text).unwrap_err())
        };
        assert!(err("args = [\"r8\"]").contains("unknown register \"r8\""));
        assert!(err("args = [\"a0\", \"a0l\"]").contains("twice"));
        assert!(err("ret = [\"eq\", \"lt\"]").contains("two conditions"));
        assert!(err("clobbers = [\"r7\"]").contains("frame"));
        assert!(err("arg = [\"r0\"]").contains("unknown field"));
        assert!(err("modes = \"none\"").contains("expected"));
        assert!(err("ecfg_on_return = 5").contains("needs modes"));
    }
}
