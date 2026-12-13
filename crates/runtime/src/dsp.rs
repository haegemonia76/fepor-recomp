//! DSP interface (0xCC005000): mailboxes, control/status and the ARAM DMA registers.
//!
//! There is no DSP core: the mailbox protocol is answered directly (HLE). Audio mixing arrives
//! with M5.1; for boot the DSP only has to come out of reset and answer its ROM handshake.

const MAILBOX_TO_DSP_H: u32 = 0x00;
const MAILBOX_TO_DSP_L: u32 = 0x02;
const MAILBOX_FROM_DSP_H: u32 = 0x04;
const MAILBOX_FROM_DSP_L: u32 = 0x06;
const CONTROL: u32 = 0x0A;
const AR_MODE: u32 = 0x16;
const AI_DMA_LEN: u32 = 0x36;
const AI_DMA_BYTES_LEFT: u32 = 0x3A;
const AR_DMA_MMADDR: u32 = 0x20;
const AR_DMA_ARADDR: u32 = 0x24;
const AR_DMA_CNT: u32 = 0x28;

/// 16 MiB of ARAM behind the DSP.
const ARAM_SIZE: usize = 0x0100_0000;

const CR_RESET: u16 = 1 << 0;
/// Interrupt status bits, cleared by writing 1: AI DMA (3), ARAM DMA (5), DSP (7).
const CR_W1C: u16 = (1 << 3) | (1 << 5) | (1 << 7);
const CR_HALT: u16 = 1 << 2;
const CR_INIT: u16 = 1 << 11;
const CR_ARINT: u16 = 1 << 5;
const CR_DSPINT: u16 = 1 << 7;

use crate::ax::{Ax, Mem};

/// Receives the audio the game plays: interleaved left/right 16-bit samples at `rate` Hz.
pub trait AudioSink: Send {
    fn push(&mut self, rate: u32, samples: &[i16]);

    /// Drop what was queued but not played yet (a save state was loaded: that audio is from another moment).
    fn discard(&mut self) {}
}

/// Mail the boot task sends once the SDK's ucode is running (DSP_INIT).
const MAIL_DSP_INIT: u32 = 0xDCD1_0000;
const CR_AIDINT: u16 = 1 << 3;
/// Most AI periods owed to a late guest (8 x 5 ms: the audio output keeps about 60 ms in hand).
const MAX_OWED: u32 = 8;

/// What the DSP ROM sends after reset to say it is ready for a boot task.
const ROM_READY_MAIL: u32 = 0x8071_FEED;
const MAIL_VALID: u32 = 0x8000_0000;

static TRACE_AUDIO: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    std::env::var("FEPOR_TRACE").is_ok_and(|v| v.split(',').any(|x| x == "audio"))
});

pub struct Dsp {
    regs: [u8; 0x100],
    control: u16,
    to_dsp: u32,
    from_dsp: u32,
    aram: Vec<u8>,
    trace: bool,
    /// The previous CPU mail was the boot task's "start vector" command.
    expect_start: bool,
    ax: Ax,
    /// The AX ucode is running (after the boot task started it).
    ax_on: bool,
    /// Finished AI DMA buffers (start address, length in bytes, sample rate) not yet handed to the sink.
    pending_audio: Vec<(u32, u32, u32)>,
    /// Audio DMA: playing, buffer length in bytes and when the current buffer finishes.
    ai_dma_on: bool,
    ai_dma_len: u32,
    /// Guest nanoseconds (`clock`) at which the current AI DMA buffer ends.
    ai_next: Option<u64>,
    /// The guest wrote the AI DMA start address since the last period: a buffer is ready to play.
    ai_start_written: bool,
    /// Periods that ended while the guest had not yet answered the previous AI interrupt (it was busy):
    /// each is raised again, one by one, as soon as the guest clears the flag.
    ai_owed: u32,
    /// Sample rate of the AI DMA (Hz), as of the last tick.
    ai_rate: u32,
    /// The AI DMA plays a buffer the AX frames do not write to (a movie's audio).
    ai_direct: bool,
    /// `FEPOR_TRACE=audio`: (since, ucode samples, ucode peak, AI buffers, AI peak) of the last second.
    tr_audio: (std::time::Instant, u32, u16, u32, u16),
}

impl Dsp {
    pub fn new() -> Dsp {
        Dsp {
            regs: [0; 0x100],
            control: 0,
            to_dsp: 0,
            from_dsp: 0,
            aram: vec![0; ARAM_SIZE],
            trace: std::env::var("FEPOR_TRACE")
                .is_ok_and(|v| v.split(',').any(|x| x == "dsp" || x == "all")),
            expect_start: false,
            ax: Ax::new(),
            ax_on: false,
            pending_audio: Vec::new(),
            ai_dma_on: false,
            ai_dma_len: 0,
            ai_next: None,
            tr_audio: (std::time::Instant::now(), 0, 0, 0, 0),
            ai_start_written: false,
            ai_owed: 0,
            ai_rate: 32_000,
            ai_direct: false,
        }
    }

    /// Advance the audio DMA clock: every finished buffer raises the AI DMA interrupt flag and is queued
    /// for `drain_audio` (the buffer is read from RAM later, where the guest memory is at hand).
    pub fn tick(&mut self, rate: u32) {
        self.tick_at(rate, crate::clock::now_ns());
    }

    fn tick_at(&mut self, rate: u32, now: u64) {
        self.ai_rate = rate;
        if !self.ai_dma_on || self.ai_dma_len == 0 {
            return;
        }
        // 16-bit stereo: 4 bytes per sample
        let period = self.ai_dma_len as u64 * 1_000_000_000 / (4 * rate as u64);
        let mut next = *self.ai_next.get_or_insert(now + period);
        while now >= next {
            next += period;
            // The guest still has the previous interrupt to answer: it is late (the thread was busy drawing).
            // The period is not lost, it is owed (below).
            if self.control & CR_AIDINT != 0 {
                self.ai_owed = (self.ai_owed + 1).min(MAX_OWED);
            }
            self.raise_ai_interrupt(rate);
        }
        // the guest answered: the periods it missed come now, back to back, so that the audio it makes for
        // them is not skipped (each AX frame it produces is 5 ms of the music and effects)
        if self.ai_owed > 0 && self.control & CR_AIDINT == 0 {
            self.ai_owed -= 1;
            self.raise_ai_interrupt(rate);
        }
        self.ai_next = Some(next);
    }

    /// One AI DMA period ends: raise the interrupt flag and, if the guest programmed a buffer since the last
    /// period, queue it.
    fn raise_ai_interrupt(&mut self, rate: u32) {
        self.control |= CR_AIDINT;
        // A buffer is pushed only if the guest programmed one since the last period. Re-reading the start
        // address regardless replayed the previous buffer whenever the guest answered late: 15 % of the
        // frames in a busy scene, heard as crackle. Now a late guest leaves a gap instead, unless the
        // period is owed (see `tick`).
        if std::mem::take(&mut self.ai_start_written) && self.pending_audio.len() < 64 {
            let start = (self.raw_read(0x30, 2) & 0x03FF) << 16 | (self.raw_read(0x32, 2) & 0xFFE0);
            self.pending_audio.push((start, self.ai_dma_len, rate));
        }
    }

    /// Hand the finished audio DMA buffers to `sink` as interleaved left/right samples.
    pub fn drain_audio(&mut self, ram: &[u8], sink: &mut dyn AudioSink) {
        use std::sync::atomic::Ordering::Relaxed;
        fepor_core::stats::AX_FRAMES.store(self.ax.frames, Relaxed);
        fepor_core::stats::AI_BUFFERS.fetch_add(self.pending_audio.len() as u64, Relaxed);
        if *TRACE_AUDIO {
            let ai_peak = self
                .pending_audio
                .iter()
                .filter_map(|(s, l, _)| {
                    ram.get((*s & 0x03FF_FFFF) as usize..(*s & 0x03FF_FFFF) as usize + *l as usize)
                })
                .flat_map(|b| {
                    b.chunks_exact(2)
                        .map(|w| i16::from_be_bytes([w[0], w[1]]).unsigned_abs())
                })
                .max()
                .unwrap_or(0);
            let t = &mut self.tr_audio;
            t.3 += self.pending_audio.len() as u32;
            t.4 = t.4.max(ai_peak);
            t.2 = t.2.max(self.ax.out.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0));
            if t.0.elapsed() >= std::time::Duration::from_secs(1) {
                eprintln!(
                    "audio: ucode {}, {} AX frames/s (peak {}); {} AI buffers/s pushed (200 needed) peak {}",
                    if self.ax_on { "loaded" } else { "ROM" },
                    (self.ax.frames - t.1 as u64),
                    t.2,
                    t.3,
                    t.4
                );
                *t = (std::time::Instant::now(), self.ax.frames as u32, 0, 0, 0);
            }
        }
        if self.ax_on {
            // What the AI DMA plays: the AX buffers (then the sound is what the AX frames mixed, in order, each
            // one as soon as the guest made it, so that a guest late for a few AI periods and catching up
            // (`tick`) leaves no hole) or another one, like the movies' audio, which the game feeds to the
            // AI DMA itself (then the AX frames are not heard at all).
            if let Some(&(start, ..)) = self.pending_audio.last() {
                self.ai_direct = !self.ax.out_addrs.contains(&(start & 0x03FF_FFFF));
            }
            if !self.ai_direct {
                self.pending_audio.clear();
                if !self.ax.out.is_empty() {
                    sink.push(self.ai_rate, &self.ax.out);
                    self.ax.out.clear();
                }
                return;
            }
            self.ax.out.clear();
        }
        for (start, len, rate) in std::mem::take(&mut self.pending_audio) {
            let s = (start & 0x03FF_FFFF) as usize;
            let Some(buf) = ram.get(s..s + len as usize) else {
                continue;
            };
            // the AI plays the first 16-bit word of each frame as the right channel, the second as the left
            let samples: Vec<i16> = buf
                .chunks_exact(4)
                .flat_map(|f| {
                    [
                        i16::from_be_bytes([f[2], f[3]]),
                        i16::from_be_bytes([f[0], f[1]]),
                    ]
                })
                .collect();
            sink.push(rate, &samples);
        }
    }

    /// An unmasked interrupt flag is set (AI DMA, ARAM DMA or DSP).
    pub fn interrupt_pending(&self) -> bool {
        let c = self.control;
        (c & (1 << 3) != 0 && c & (1 << 4) != 0)
            || (c & (1 << 5) != 0 && c & (1 << 6) != 0)
            || (c & (1 << 7) != 0 && c & (1 << 8) != 0)
    }

    pub fn read(&mut self, off: u32, size: u32) -> u32 {
        match (off, size) {
            (CONTROL, 2) => self.control as u32,
            // bit 0: the ARAM controller is ready (the SDK spins on it after configuring the memory)
            (AR_MODE, 2) => self.raw_read(off, size) | 1,
            (AI_DMA_BYTES_LEFT, 2) => 0,
            (MAILBOX_FROM_DSP_H, 2) => self.from_dsp >> 16,
            (MAILBOX_FROM_DSP_L, 2) => {
                let v = self.from_dsp & 0xFFFF;
                if self.trace {
                    eprintln!("dsp: cpu reads mail {:#010x}", self.from_dsp);
                }
                self.from_dsp &= !MAIL_VALID; // reading the low half consumes the mail
                v
            }
            (MAILBOX_TO_DSP_H, 2) => self.to_dsp >> 16,
            (MAILBOX_TO_DSP_L, 2) => self.to_dsp & 0xFFFF,
            _ => self.raw_read(off, size),
        }
    }

    /// `ram` is main memory, for the ARAM DMA.
    pub fn write(&mut self, off: u32, value: u32, size: u32, ram: &mut [u8]) {
        match (off, size) {
            (CONTROL, 2) => {
                let v = value as u16;
                if self.trace {
                    eprintln!("dsp: control <- {v:#06x} (was {:#06x})", self.control);
                }
                let was_halted = self.control & CR_HALT != 0;
                let flags = self.control & CR_W1C & !(v & CR_W1C);
                self.control = (v & !CR_W1C & !CR_RESET & !CR_INIT) | flags;
                if was_halted && v & CR_HALT == 0 && v & CR_RESET == 0 {
                    // The boot task the SDK uploaded starts and reports in (contents are not inspected).
                    self.from_dsp = MAIL_VALID | 0x0001;
                }
                if v & CR_RESET != 0 {
                    // reset completes immediately and the ROM announces itself
                    self.from_dsp = ROM_READY_MAIL;
                }
                // DSPINIT is answered immediately as well: the DSP clears it when its init is done
            }
            (MAILBOX_TO_DSP_H, 2) => self.to_dsp = (self.to_dsp & 0xFFFF) | (value & 0x7FFF) << 16,
            (MAILBOX_TO_DSP_L, 2) => {
                // the DSP consumes mail immediately: the valid flag never stays set for the CPU to poll
                self.to_dsp = (self.to_dsp & 0x7FFF_0000) | (value & 0xFFFF);
                let mail = self.to_dsp | MAIL_VALID;
                if self.trace {
                    eprintln!("dsp: mail from cpu {mail:#010x}");
                }
                if self.expect_start {
                    // boot task complete: the uploaded ucode starts and announces itself with an interrupt
                    self.expect_start = false;
                    self.from_dsp = MAIL_DSP_INIT;
                    self.control |= CR_DSPINT;
                    self.ax_on = true;
                    self.ax = Ax::new();
                } else if self.ax_on {
                    let mut mem = Mem {
                        ram,
                        aram: &self.aram,
                    };
                    if let Some(reply) = self.ax.handle_mail(mail, &mut mem) {
                        self.from_dsp = reply;
                        self.control |= CR_DSPINT;
                    }
                    if self.ax.reset_requested {
                        // back to the ROM: the next boot task upload starts a new ucode
                        self.ax_on = false;
                    }
                } else if mail == 0x80F3_D001 {
                    self.expect_start = true;
                }
            }
            (AR_DMA_CNT, 4) => {
                self.raw_write(off, value, size);
                self.aram_dma(ram);
            }
            (0x2A, 2) => {
                // the SDK writes the count as two halves; the low one starts the transfer
                self.raw_write(off, value, size);
                if self.raw_read(AR_DMA_CNT, 4) & 0x7FFF_FFFF != 0 {
                    self.aram_dma(ram);
                }
            }
            (0x30, 2) | (0x32, 2) => {
                self.raw_write(off, value, size);
                self.ai_start_written = true;
            }
            (AI_DMA_LEN, 2) => {
                self.raw_write(off, value, size);
                self.ai_dma_on = value & 0x8000 != 0;
                self.ai_dma_len = (value & 0x7FFF) * 32;
                if !self.ai_dma_on {
                    self.ai_next = None;
                }
            }
            _ => self.raw_write(off, value, size),
        }
    }

    /// Copy between main memory and ARAM; completes immediately and raises the ARAM interrupt flag.
    fn aram_dma(&mut self, ram: &mut [u8]) {
        let mm = (self.raw_read(AR_DMA_MMADDR, 4) & 0x03FF_FFFF) as usize;
        let ar = (self.raw_read(AR_DMA_ARADDR, 4) as usize) & (ARAM_SIZE - 1);
        let cnt = self.raw_read(AR_DMA_CNT, 4);
        let len = (cnt & 0x7FFF_FFFF) as usize;
        if self.trace {
            eprintln!(
                "dsp: aram dma {} main {mm:#x} aram {ar:#x} len {len:#x}",
                if cnt >> 31 != 0 {
                    "aram->main"
                } else {
                    "main->aram"
                }
            );
        }
        let n = len.min(ARAM_SIZE - ar).min(ram.len().saturating_sub(mm));
        if cnt & 0x8000_0000 == 0 {
            self.aram[ar..ar + n].copy_from_slice(&ram[mm..mm + n]);
        } else {
            ram[mm..mm + n].copy_from_slice(&self.aram[ar..ar + n]);
        }
        self.raw_write(AR_DMA_CNT, 0, 4);
        self.control |= CR_ARINT;
    }

    fn raw_read(&self, off: u32, size: u32) -> u32 {
        let (o, n) = (off as usize, size as usize);
        self.regs[o..o + n]
            .iter()
            .fold(0u32, |a, &b| a << 8 | b as u32)
    }

    fn raw_write(&mut self, off: u32, value: u32, size: u32) {
        let (o, n) = (off as usize, size as usize);
        for i in 0..n {
            self.regs[o + i] = (value >> (8 * (n - 1 - i))) as u8;
        }
    }
}

impl Default for Dsp {
    fn default() -> Self {
        Dsp::new()
    }
}

impl Dsp {
    pub fn save(&self, w: &mut fepor_core::snap::W) {
        w.bytes(&self.regs);
        w.u16(self.control);
        w.u32(self.to_dsp);
        w.u32(self.from_dsp);
        w.bytes(&self.aram);
        w.bool(self.expect_start);
        self.ax.save(w);
        w.bool(self.ax_on);
        w.bool(self.ai_dma_on);
        w.u32(self.ai_dma_len);
        // when the current buffer finishes, relative to now (may already be past)
        w.bool(self.ai_next.is_some());
        w.u64(self.ai_next.map_or(0, crate::state::until));
        w.bool(self.ai_start_written);
    }

    pub fn load(&mut self, r: &mut fepor_core::snap::R) {
        r.bytes_into(&mut self.regs);
        self.control = r.u16();
        self.to_dsp = r.u32();
        self.from_dsp = r.u32();
        r.bytes_into(&mut self.aram);
        self.expect_start = r.bool();
        self.ax.load(r);
        self.ax_on = r.bool();
        self.ai_dma_on = r.bool();
        self.ai_dma_len = r.u32();
        let has_next = r.bool();
        let next = r.u64();
        self.ai_next = has_next.then(|| crate::state::from_now(next));
        self.ai_start_written = r.bool();
        self.ai_owed = 0;
        // buffers the old audio output had not played yet belong to a moment that no longer exists
        self.pending_audio.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 32_000;
    /// 160 frames = 640 bytes = 5 ms at 32 kHz
    const PERIOD: u64 = 5_000_000;

    fn dsp() -> Dsp {
        let mut d = Dsp::new();
        d.ai_dma_on = true;
        d.ai_dma_len = 640;
        d
    }

    /// The guest's AI interrupt handler: clear the flag, program the next buffer.
    fn answer(d: &mut Dsp) {
        d.control &= !CR_AIDINT;
        d.ai_start_written = true;
    }

    #[test]
    fn a_late_guest_gets_the_periods_it_missed_back_to_back() {
        let mut d = dsp();
        d.tick_at(RATE, 0); // starts the clock
        d.tick_at(RATE, PERIOD);
        assert!(d.control & CR_AIDINT != 0);
        answer(&mut d); // on time: its buffer is queued at the next period
        d.tick_at(RATE, 2 * PERIOD);
        assert_eq!(d.pending_audio.len(), 1);
        // the guest is busy for four periods and the flag stays up
        d.tick_at(RATE, 6 * PERIOD);
        assert_eq!(d.ai_owed, 4);
        // it answers: each following tick raises one owed period and queues the buffer it just programmed
        for n in 2..=4 {
            answer(&mut d);
            d.tick_at(RATE, 6 * PERIOD);
            assert_eq!(d.pending_audio.len(), n, "buffer {n}");
        }
        answer(&mut d);
        d.tick_at(RATE, 6 * PERIOD);
        d.control &= !CR_AIDINT;
        d.tick_at(RATE, 6 * PERIOD);
        assert_eq!(d.ai_owed, 0);
    }

    #[test]
    fn owed_periods_are_capped() {
        let mut d = dsp();
        d.tick_at(RATE, 0);
        d.tick_at(RATE, 1000 * PERIOD);
        assert_eq!(d.ai_owed, MAX_OWED);
    }
}
