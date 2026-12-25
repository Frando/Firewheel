//! Checks claims about firewheel-cpal 0.15 on this machine's audio, and its drift handling in simulation.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cpal::HostId;
use firewheel_core::channel_config::{ChannelConfig, ChannelCount};
use firewheel_core::node::{
    AudioNode, AudioNodeInfo, AudioNodeProcessor, ConstructProcessorContext, EmptyConfig,
    NodeError, ProcBuffers, ProcExtra, ProcInfo, ProcessStatus, StreamStatus,
};
use firewheel_cpal::{CpalConfig, CpalInputConfig, CpalOutputConfig, CpalStream};
use firewheel_graph::{FirewheelConfig, FirewheelContext};
use fixed_resample::{PushStatus, ReadStatus, ResamplingChannelConfig};

const RATE: u32 = 48_000;
const POLL: Duration = Duration::from_millis(10);

static PANIC: Mutex<Option<String>> = Mutex::new(None);

/// Counters the probe node fills on the audio thread.
#[derive(Default)]
struct Stats {
    callbacks: AtomicU64,
    flagged: AtomicU64,
    first_flagged: AtomicU64,
    last_dropped: AtomicU64,
    max_callback: AtomicU64,
    min_callback: AtomicU64,
    stall_ms: AtomicU64,
    did_stall: AtomicBool,
}

/// A node that writes silence and records what the backend reports per callback.
#[derive(Clone)]
struct Probe(Arc<Stats>);

impl AudioNode for Probe {
    type Configuration = EmptyConfig;

    fn info(&self, _: &Self::Configuration) -> Result<AudioNodeInfo, NodeError> {
        Ok(AudioNodeInfo::new()
            .debug_name("probe")
            .channel_config(ChannelConfig::new(ChannelCount::ZERO, ChannelCount::STEREO)))
    }

    fn construct_processor(
        &self,
        _: &Self::Configuration,
        _: ConstructProcessorContext,
    ) -> Result<impl AudioNodeProcessor, NodeError> {
        Ok(ProbeProcessor {
            stats: self.0.clone(),
            callback: None,
            frames: 0,
        })
    }
}

struct ProbeProcessor {
    stats: Arc<Stats>,
    callback: Option<Duration>,
    frames: u64,
}

impl ProbeProcessor {
    fn close_callback(&mut self) {
        let s = &self.stats;
        s.max_callback.fetch_max(self.frames, Ordering::Relaxed);
        s.min_callback.fetch_min(self.frames, Ordering::Relaxed);
    }
}

impl AudioNodeProcessor for ProbeProcessor {
    fn process(
        &mut self,
        info: &ProcInfo,
        buffers: ProcBuffers,
        _: &mut ProcExtra,
    ) -> ProcessStatus {
        for out in buffers.outputs.iter_mut() {
            out.fill(0.0);
        }
        // Every block of one callback carries the same time since the stream start.
        if self.callback != Some(info.duration_since_stream_start) {
            if self.callback.is_some() {
                self.close_callback();
            }
            self.callback = Some(info.duration_since_stream_start);
            self.frames = 0;
            let s = &self.stats;
            let n = s.callbacks.fetch_add(1, Ordering::Relaxed) + 1;
            if info.stream_status.contains(StreamStatus::OUTPUT_UNDERFLOW)
                && s.flagged.fetch_add(1, Ordering::Relaxed) == 0
            {
                s.first_flagged.store(n, Ordering::Relaxed);
            }
            s.last_dropped
                .store(u64::from(info.dropped_frames), Ordering::Relaxed);
            let stall = s.stall_ms.load(Ordering::Relaxed);
            if stall > 0 && n == 100 && !s.did_stall.swap(true, Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(stall));
            }
        }
        self.frames += info.frames as u64;
        ProcessStatus::OutputsModified
    }
}

fn host(name: &str) -> Option<HostId> {
    match name {
        "alsa" => Some(HostId::Alsa),
        "pulse" => Some(HostId::PulseAudio),
        _ => None,
    }
}

/// Runs a stream for `secs` and prints what the probe saw.
fn run(host_name: &str, block: Option<u32>, input: bool, stall_ms: u64, secs: u64) {
    std::panic::set_hook(Box::new(|p| {
        eprintln!("panic hook: {p}");
        *PANIC.lock().unwrap() = Some(p.to_string());
    }));
    let mut cx = FirewheelContext::new(FirewheelConfig {
        num_graph_inputs: ChannelCount::STEREO,
        ..FirewheelConfig::default()
    });
    let stats = Arc::new(Stats {
        min_callback: AtomicU64::new(u64::MAX),
        stall_ms: AtomicU64::new(stall_ms),
        ..Stats::default()
    });
    let probe = cx.add_node(Probe(stats.clone()), None).unwrap();
    cx.connect(probe, cx.graph_out_node_id(), &[(0, 0), (1, 1)], false)
        .unwrap();
    let config = CpalConfig {
        output: CpalOutputConfig {
            host: host(host_name),
            desired_sample_rate: Some(RATE),
            desired_block_frames: block,
            ..CpalOutputConfig::default()
        },
        input: input.then(|| CpalInputConfig {
            host: host(host_name),
            desired_block_frames: block,
            fail_on_no_input: true,
            ..CpalInputConfig::default()
        }),
    };
    let mut stream = CpalStream::new(&mut cx, config).unwrap();
    println!("stream: {:?}", stream.info());
    let start = Instant::now();
    let mut errors = Vec::new();
    while start.elapsed() < Duration::from_secs(secs) {
        let _ = cx.update();
        errors.extend(stream.poll_status().map(|e| e.to_string()));
        if !stream.all_streams_ok() {
            break;
        }
        std::thread::sleep(POLL);
    }
    let s = &stats;
    println!("ran: {:.2} s", start.elapsed().as_secs_f64());
    println!("callbacks: {}", s.callbacks.load(Ordering::Relaxed));
    println!(
        "flagged OUTPUT_UNDERFLOW: {}",
        s.flagged.load(Ordering::Relaxed)
    );
    println!(
        "first flagged callback: {}",
        s.first_flagged.load(Ordering::Relaxed)
    );
    println!(
        "last dropped_frames: {}",
        s.last_dropped.load(Ordering::Relaxed)
    );
    println!(
        "callback frames: min {} max {}",
        s.min_callback.load(Ordering::Relaxed),
        s.max_callback.load(Ordering::Relaxed)
    );
    println!("streams ok: {}", stream.all_streams_ok());
    println!("cpal errors (xruns and others): {errors:?}");
    println!("panic: {:?}", PANIC.lock().unwrap().take());
}

/// Simulates an input card that runs `ppm` fast against the output card, as firewheel-cpal joins them.
fn drift(ppm: f64, secs: u64, block: usize) {
    let (mut prod, mut cons) = fixed_resample::resampling_channel::<f32>(
        1,
        RATE,
        RATE,
        true,
        ResamplingChannelConfig::default(),
    );
    let in_rate = f64::from(RATE) * (1.0 + ppm * 1e-6);
    let input = vec![1.0f32; block * 2];
    let mut output = vec![0f32; block];
    let (mut in_due, mut in_done) = (0f64, 0u64);
    let (mut zeros, mut discarded, mut underflows) = (Vec::new(), Vec::new(), 0u64);
    let blocks = secs * u64::from(RATE) / block as u64;
    for b in 0..blocks {
        in_due += in_rate * block as f64 / f64::from(RATE);
        while (in_done as f64) + (block as f64) <= in_due {
            if let PushStatus::UnderflowCorrected {
                num_zero_frames_pushed,
            } = prod.push_interleaved(&input[..block])
            {
                zeros.push((b * block as u64, num_zero_frames_pushed));
            }
            in_done += block as u64;
        }
        match cons.read_interleaved(&mut output, false) {
            ReadStatus::OverflowCorrected {
                num_frames_discarded,
            } => discarded.push((b * block as u64, num_frames_discarded)),
            ReadStatus::UnderflowOccurred { .. } => underflows += 1,
            _ => {}
        }
    }
    let at = |v: &[(u64, usize)]| -> Vec<String> {
        v.iter()
            .take(5)
            .map(|(f, n)| format!("{:.1} s: {n} frames", *f as f64 / f64::from(RATE)))
            .collect()
    };
    println!(
        "drift {ppm} ppm over {secs} s, block {block}, latency {:.3} s",
        cons.latency_seconds()
    );
    println!("discard events: {} {:?}", discarded.len(), at(&discarded));
    println!("zero insert events: {} {:?}", zeros.len(), at(&zeros));
    println!("read underflows (partial zeros): {underflows}");
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, d: &str| args.get(i).cloned().unwrap_or_else(|| d.to_owned());
    match arg(0, "").as_str() {
        "run" => {
            let block = arg(2, "1024");
            let block = (block != "default").then(|| block.parse().unwrap());
            run(
                &arg(1, "alsa"),
                block,
                arg(3, "noinput") == "input",
                arg(4, "0").parse().unwrap(),
                arg(5, "3").parse().unwrap(),
            );
        }
        "drift" => drift(
            arg(1, "100").parse().unwrap(),
            arg(2, "600").parse().unwrap(),
            arg(3, "480").parse().unwrap(),
        ),
        _ => eprintln!(
            "usage: run <alsa|pulse|default> <block|default> <input|noinput> <stall_ms> <secs> | drift <ppm> <secs> <block>"
        ),
    }
}
