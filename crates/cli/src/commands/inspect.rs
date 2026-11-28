//! Small inspection helpers for working on the lifter and analysis.

use std::collections::BTreeMap;

use ppc750cl::Ins;

use crate::session::{Fail, Options, Session};

pub fn parse_addr(s: &str) -> Result<u32, String> {
    let t = s.trim_start_matches("0x");
    u32::from_str_radix(t, 16).map_err(|e| format!("bad address {s:?}: {e}"))
}

pub fn disasm(opts: &Options, addr: u32, count: u32) -> Result<(), Fail> {
    let session = Session::open(opts)?;
    for k in 0..count {
        let a = addr + 4 * k;
        let word = session
            .dol
            .read_u32(a)
            .ok_or_else(|| Fail::Usage(format!("{a:#010x} is outside the DOL image")))?;
        let p = Ins::new(word).simplified();
        let args: Vec<String> = p.args_iter().map(|x| x.to_string()).collect();
        println!("{a:08x}: {word:08x}  {} {}", p.mnemonic, args.join(", "));
    }
    Ok(())
}

pub fn opcodes(opts: &Options) -> Result<(), Fail> {
    let session = Session::open(opts)?;
    let mut hist: BTreeMap<String, usize> = BTreeMap::new();
    for s in session.dol.text_sections() {
        for w in session.dol.section_bytes(s).chunks_exact(4) {
            let ins = Ins::new(u32::from_be_bytes(w.try_into().unwrap()));
            *hist.entry(format!("{:?}", ins.op)).or_default() += 1;
        }
    }
    let mut rows: Vec<_> = hist.into_iter().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    for (op, n) in rows {
        println!("{op} {n}");
    }
    Ok(())
}

/// Every occurrence of an opcode, with the function (from the analysis) it sits in.
pub fn find(opts: &Options, op: Option<&str>, callers: Option<u32>) -> Result<(), Fail> {
    let session = Session::open(opts)?;
    let analysis = fepor_core::analysis::analyze(&session.dol, &session.analysis_cfg);
    for s in session.dol.text_sections() {
        for (k, w) in session.dol.section_bytes(s).chunks_exact(4).enumerate() {
            let a = s.addr + 4 * k as u32;
            let ins = Ins::new(u32::from_be_bytes(w.try_into().unwrap()));
            let hit = match (op, callers) {
                (Some(op), _) => format!("{:?}", ins.op).eq_ignore_ascii_case(op),
                (None, Some(t)) => {
                    ins.is_direct_branch()
                        && ins.branch_dest(a) == Some(t)
                        && (ins.op == ppc750cl::Opcode::B)
                }
                (None, None) => return Err(Fail::Usage("find needs --op or --callers".into())),
            };
            if hit {
                let i = analysis.functions.partition_point(|f| f.start <= a);
                let func = i
                    .checked_sub(1)
                    .map(|i| &analysis.functions[i])
                    .filter(|f| a < f.end);
                let p = ins.simplified();
                let args: Vec<String> = p.args_iter().map(|x| x.to_string()).collect();
                println!(
                    "{a:08x}  {} {}  in {}",
                    p.mnemonic,
                    args.join(", "),
                    func.map_or("-".to_string(), |f| format!("{:08x}", f.start))
                );
            }
        }
    }
    Ok(())
}

/// Where an address is referenced as data (function pointers, vtables) or built with `lis` + `addi`/`ori`.
pub fn pointers(opts: &Options, target: u32) -> Result<(), Fail> {
    let session = Session::open(opts)?;
    for s in session.dol.data_sections() {
        for (k, w) in session.dol.section_bytes(s).chunks_exact(4).enumerate() {
            if u32::from_be_bytes(w.try_into().unwrap()) == target {
                println!("data  {:08x}", s.addr + 4 * k as u32);
            }
        }
    }
    let (hi, lo) = (target >> 16, target & 0xFFFF);
    for s in session.dol.text_sections() {
        let words: Vec<u32> = session
            .dol
            .section_bytes(s)
            .chunks_exact(4)
            .map(|w| u32::from_be_bytes(w.try_into().unwrap()))
            .collect();
        for (i, &w) in words.iter().enumerate() {
            // lis rD, hi
            if w >> 26 != 15 || (w >> 16) & 31 != 0 || w & 0xFFFF != hi {
                // addis with the sign-adjusted high half when the low half is negative as an addi
                if !(w >> 26 == 15
                    && (w >> 16) & 31 == 0
                    && w & 0xFFFF == (target.wrapping_add(0x8000) >> 16))
                {
                    continue;
                }
            }
            let rd = (w >> 21) & 31;
            for &n in words.iter().skip(i + 1).take(6) {
                let is_ori = n >> 26 == 24 && (n >> 16) & 31 == rd && n & 0xFFFF == lo;
                let is_addi = n >> 26 == 14
                    && (n >> 16) & 31 == rd
                    && (n & 0xFFFF) as i16 as i32 == (lo as i16) as i32
                    && w & 0xFFFF == (target.wrapping_add(0x8000) >> 16);
                if is_ori || is_addi {
                    println!("code  {:08x}", s.addr + 4 * i as u32);
                }
            }
        }
    }
    Ok(())
}

/// Every file on the disc: disc offset, size and path.
pub fn ls(opts: &Options) -> Result<(), Fail> {
    let session = Session::open(opts)?;
    for f in session.disc.files() {
        println!("{:#011x} {:>10} {}", f.offset, f.size, f.path);
    }
    Ok(())
}

/// Structural check of a raw memory card image.
pub fn card_info(image: &std::path::Path) -> Result<(), Fail> {
    let data =
        std::fs::read(image).map_err(|e| Fail::Usage(format!("{}: {e}", image.display())))?;
    let info = fepor_core::memcard::inspect(&data).map_err(Fail::Usage)?;
    println!(
        "{} Mbit ({} blocks), {}",
        info.size_mbit,
        info.size_mbit * 16 - 5,
        if info.formatted {
            "formatted"
        } else {
            "not formatted"
        }
    );
    println!(
        "header {}; directory {:?}; BAT {:?}; {} free blocks",
        if info.header_ok { "ok" } else { "BAD" },
        info.dir_ok,
        info.bat_ok,
        info.free_blocks
    );
    for s in &info.saves {
        println!(
            "  {}{} {:<32} first block {:>4}, {} blocks",
            s.game_code, s.maker_code, s.file_name, s.first_block, s.blocks
        );
    }
    Ok(())
}

/// Add a `.gci` save to a raw card image (in place).
pub fn card_import(image: &std::path::Path, gci: &std::path::Path) -> Result<(), Fail> {
    let mut card =
        std::fs::read(image).map_err(|e| Fail::Usage(format!("{}: {e}", image.display())))?;
    let save = std::fs::read(gci).map_err(|e| Fail::Usage(format!("{}: {e}", gci.display())))?;
    fepor_core::memcard::import_gci(&mut card, &save).map_err(Fail::Usage)?;
    std::fs::write(image, card).map_err(|e| Fail::Other(e.to_string()))?;
    println!("imported {}", gci.display());
    Ok(())
}

/// Take a save off a raw card image as `.gci`.
pub fn card_export(
    image: &std::path::Path,
    out: &std::path::Path,
    name: Option<&str>,
) -> Result<(), Fail> {
    let card =
        std::fs::read(image).map_err(|e| Fail::Usage(format!("{}: {e}", image.display())))?;
    let saves = fepor_core::memcard::list(&card).map_err(Fail::Usage)?;
    let (found, idx) = saves
        .iter()
        .find(|(n, _)| name.is_none_or(|w| w == n))
        .ok_or_else(|| {
            Fail::Usage(format!(
                "no save{} on the card",
                name.map(|n| format!(" named {n}")).unwrap_or_default()
            ))
        })?;
    let gci = fepor_core::memcard::export_gci(&card, *idx).map_err(Fail::Usage)?;
    std::fs::write(out, gci).map_err(|e| Fail::Other(e.to_string()))?;
    println!("exported {found} to {}", out.display());
    Ok(())
}

fn region(region: &str) -> Result<&'static str, Fail> {
    ["EUR", "USA", "JAP"]
        .into_iter()
        .find(|r| r.eq_ignore_ascii_case(region))
        .ok_or_else(|| Fail::Usage(format!("unknown region {region}: use EUR, USA or JAP")))
}

/// Replace the slot-A card by a Dolphin `.raw` card; the old one is backed up first. The game must not be running
/// (it holds the card and would write its own copy back).
pub fn card_import_raw(opts: &Options, raw: &std::path::Path, reg: &str) -> Result<(), Fail> {
    let (data, reg) = (opts.output()?, region(reg)?);
    let card = fepor_core::memcard::card_path(data, reg);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let backups = fepor_core::memcard::backups_dir(data);
    let keep = fepor_core::settings::Settings::load(&fepor_core::settings::path_in(data)).game.card_backups;
    if let Some(dir) = card.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Fail::Other(e.to_string()))?;
    }
    fepor_core::memcard::import_raw(&card, raw, reg, &backups, keep as usize, now).map_err(Fail::Usage)?;
    println!("{} is now the card of slot A ({}); the previous card is in {}", raw.display(), card.display(), backups.display());
    Ok(())
}

/// Write the slot-A card as a Dolphin `.raw` file.
pub fn card_export_raw(opts: &Options, out: &std::path::Path, reg: &str) -> Result<(), Fail> {
    let (data, reg) = (opts.output()?, region(reg)?);
    let card = fepor_core::memcard::card_path(data, reg);
    fepor_core::memcard::export_raw(&card, out, reg).map_err(Fail::Usage)?;
    println!("exported {} to {}", card.display(), out.display());
    Ok(())
}
