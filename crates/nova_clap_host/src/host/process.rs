//! Process calls: one block with audio and events, and a timed run of many.

use super::*;

impl ClapTestHost {
    /// Times `calls` process calls of `frames` samples of stereo noise on the main ports,
    /// with nothing allocated between calls (the same buffers every time, outputs separate
    /// from inputs), for measuring the plugin's per-call cost. With `automate =
    /// Some((param_id, time))`, every call carries one value for `param_id` at sample
    /// `time`, alternating between two values. Returns the total time of the calls alone.
    ///
    /// # Panics
    ///
    /// When the plugin lacks `process`. The plugin must be active.
    pub fn time_process(
        &mut self,
        frames: usize,
        calls: usize,
        automate: Option<(u32, u32)>,
    ) -> std::time::Duration {
        let channels = |ports: &[u32]| ports.first().copied().unwrap_or(0) as usize;
        let mut seed = 0x9e37_79b9_u32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as f32 / u32::MAX as f32 - 0.5
        };
        let mut inputs: Vec<Vec<f32>> = (0..channels(&self.inputs))
            .map(|_| (0..frames).map(|_| noise()).collect())
            .collect();
        let mut outputs = vec![vec![0.0_f32; frames]; channels(&self.outputs)];
        let mut in_pointers: Vec<*mut f32> = inputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let mut out_pointers: Vec<*mut f32> = outputs.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let buffer = |pointers: &mut Vec<*mut f32>| clap_audio_buffer {
            data32: pointers.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: pointers.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let in_buffers: Vec<clap_audio_buffer> = (!in_pointers.is_empty())
            .then(|| buffer(&mut in_pointers))
            .into_iter()
            .collect();
        let mut out_buffers: Vec<clap_audio_buffer> = (!out_pointers.is_empty())
            .then(|| buffer(&mut out_pointers))
            .into_iter()
            .collect();
        let values = automate.map(|(param_id, time)| {
            [0.25, 0.75].map(|value| {
                vec![raw_event(&TestEvent::Param {
                    time,
                    param_id,
                    value,
                })]
            })
        });
        let mut no_events: Vec<RawEvent> = Vec::new();
        // Output events are taken and dropped: nothing to allocate between calls.
        unsafe extern "C" fn discard(
            _: *const clap_output_events,
            _: *const clap_sys::events::clap_event_header,
        ) -> bool {
            true
        }
        let out_events = clap_output_events {
            ctx: ptr::null_mut(),
            try_push: Some(discard),
        };
        let lists: Vec<clap_input_events> = match &values {
            Some(values) => values
                .iter()
                .map(|events| clap_input_events {
                    ctx: events as *const Vec<RawEvent> as *mut c_void,
                    size: Some(events_size),
                    get: Some(events_get),
                })
                .collect(),
            None => vec![clap_input_events {
                ctx: &mut no_events as *mut Vec<RawEvent> as *mut c_void,
                size: Some(events_size),
                get: Some(events_get),
            }],
        };
        let mut process = clap_process {
            steady_time: self.steady_time,
            frames_count: frames as u32,
            transport: ptr::null(),
            audio_inputs: if in_buffers.is_empty() {
                ptr::null()
            } else {
                in_buffers.as_ptr()
            },
            audio_outputs: if out_buffers.is_empty() {
                ptr::null_mut()
            } else {
                out_buffers.as_mut_ptr()
            },
            audio_inputs_count: in_buffers.len() as u32,
            audio_outputs_count: out_buffers.len() as u32,
            in_events: ptr::null(),
            out_events: &out_events,
        };
        // SAFETY: the plugin is active; every pointer in `process` outlives the calls.
        let process_fn = unsafe { (*self.plugin).process.unwrap() };
        let started = std::time::Instant::now();
        for call in 0..calls {
            process.in_events = &lists[call % lists.len()];
            // SAFETY: as above.
            unsafe { process_fn(self.plugin, &process) };
            process.steady_time += frames as i64;
        }
        let elapsed = started.elapsed();
        self.steady_time = process.steady_time;
        elapsed
    }

    /// One process call of `frames` samples. `input` is the first input port, one Vec per
    /// channel (ignored without one); shorter inputs are padded with silence.
    ///
    /// # Panics
    ///
    /// As [`process_ports`](Self::process_ports).
    pub fn process(
        &mut self,
        frames: usize,
        input: &[Vec<f32>],
        events: &[TestEvent],
        transport: Option<TestTransport>,
    ) -> TestOutput {
        self.process_ports(frames, &[input.to_vec()], events, transport)
    }

    /// One process call with audio for every input port (`inputs[port][channel]`);
    /// missing ports and channels are silent, short ones padded with silence.
    ///
    /// # Panics
    ///
    /// When the plugin lacks `process`. The plugin must be active.
    pub fn process_ports(
        &mut self,
        frames: usize,
        inputs: &[Vec<Vec<f32>>],
        events: &[TestEvent],
        transport: Option<TestTransport>,
    ) -> TestOutput {
        let mut in_channels: Vec<Vec<Vec<f32>>> = self
            .inputs
            .iter()
            .enumerate()
            .map(|(port, &channels)| {
                (0..channels as usize)
                    .map(|channel| {
                        let mut samples = inputs
                            .get(port)
                            .and_then(|p| p.get(channel))
                            .cloned()
                            .unwrap_or_default();
                        samples.resize(frames, 0.0);
                        samples
                    })
                    .collect()
            })
            .collect();
        let mut out_channels: Vec<Vec<Vec<f32>>> = self
            .outputs
            .iter()
            .map(|&channels| vec![vec![0.0_f32; frames]; channels as usize])
            .collect();
        // 64-bit mode: the same audio as f64, read back into the f32 buffers afterwards.
        let mut in_wide: Vec<Vec<Vec<f64>>> = if self.double {
            in_channels
                .iter()
                .map(|port| {
                    port.iter()
                        .map(|c| c.iter().map(|&x| f64::from(x)).collect())
                        .collect()
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut out_wide: Vec<Vec<Vec<f64>>> = if self.double {
            out_channels
                .iter()
                .map(|port| port.iter().map(|c| vec![0.0; c.len()]).collect())
                .collect()
        } else {
            Vec::new()
        };
        let mut in_wide_pointers: Vec<Vec<*mut f64>> = in_wide
            .iter_mut()
            .map(|port| port.iter_mut().map(|c| c.as_mut_ptr()).collect())
            .collect();
        let mut out_wide_pointers: Vec<Vec<*mut f64>> = out_wide
            .iter_mut()
            .map(|port| port.iter_mut().map(|c| c.as_mut_ptr()).collect())
            .collect();
        let mut in_pointers: Vec<Vec<*mut f32>> = in_channels
            .iter_mut()
            .map(|port| port.iter_mut().map(|c| c.as_mut_ptr()).collect())
            .collect();
        let mut out_pointers: Vec<Vec<*mut f32>> = out_channels
            .iter_mut()
            .map(|port| port.iter_mut().map(|c| c.as_mut_ptr()).collect())
            .collect();
        let buffer = |narrow: &mut Vec<*mut f32>, wide: Option<&mut Vec<*mut f64>>| match wide {
            Some(wide) => clap_audio_buffer {
                data32: ptr::null_mut(),
                data64: wide.as_mut_ptr(),
                channel_count: wide.len() as u32,
                latency: 0,
                constant_mask: 0,
            },
            None => clap_audio_buffer {
                data32: narrow.as_mut_ptr(),
                data64: ptr::null_mut(),
                channel_count: narrow.len() as u32,
                latency: 0,
                constant_mask: 0,
            },
        };
        let in_buffers: Vec<clap_audio_buffer> = in_pointers
            .iter_mut()
            .enumerate()
            .map(|(port, pointers)| buffer(pointers, in_wide_pointers.get_mut(port)))
            .collect();
        let mut out_buffers: Vec<clap_audio_buffer> = out_pointers
            .iter_mut()
            .enumerate()
            .map(|(port, pointers)| buffer(pointers, out_wide_pointers.get_mut(port)))
            .collect();
        let mut sorted: Vec<&TestEvent> = events.iter().collect();
        sorted.sort_by_key(|event| event.time());
        let mut raw: Vec<RawEvent> = sorted.into_iter().map(raw_event).collect();
        let in_events = clap_input_events {
            ctx: &mut raw as *mut Vec<RawEvent> as *mut c_void,
            size: Some(events_size),
            get: Some(events_get),
        };
        // Output callbacks run inside the plugin's process call, where debug builds abort
        // on allocation: reserve room up front (events past this are dropped).
        let mut output = TestOutput {
            note_ends: Vec::with_capacity(OUTPUT_CAPACITY),
            params: Vec::with_capacity(OUTPUT_CAPACITY),
            gestures: Vec::with_capacity(OUTPUT_CAPACITY),
            notes_on: Vec::with_capacity(OUTPUT_CAPACITY),
            notes_off: Vec::with_capacity(OUTPUT_CAPACITY),
            midi: Vec::with_capacity(OUTPUT_CAPACITY),
            midi2: Vec::with_capacity(OUTPUT_CAPACITY),
            sysex: Vec::with_capacity(SYSEX_CAPACITY),
            order: Vec::with_capacity(OUTPUT_CAPACITY),
            sysex_scratch: (0..SYSEX_CAPACITY)
                .map(|_| Vec::with_capacity(SYSEX_MAX_BYTES))
                .collect(),
            ..TestOutput::default()
        };
        let out_events = clap_output_events {
            ctx: &mut output as *mut TestOutput as *mut c_void,
            try_push: Some(events_push),
        };
        let transport = transport.map(|transport| clap_event_transport {
            header: header(
                size_of::<clap_event_transport>(),
                0,
                clap_sys::events::CLAP_EVENT_TRANSPORT,
            ),
            flags: CLAP_TRANSPORT_HAS_TEMPO
                | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
                | if transport.playing {
                    CLAP_TRANSPORT_IS_PLAYING
                } else {
                    0
                },
            song_pos_beats: (transport.beats * CLAP_BEATTIME_FACTOR as f64) as i64,
            song_pos_seconds: 0,
            tempo: transport.tempo,
            tempo_inc: 0.0,
            loop_start_beats: 0,
            loop_end_beats: 0,
            loop_start_seconds: 0,
            loop_end_seconds: 0,
            bar_start: 0,
            bar_number: 0,
            tsig_num: 4,
            tsig_denom: 4,
        });
        let process = clap_process {
            steady_time: self.steady_time,
            frames_count: frames as u32,
            transport: transport.as_ref().map_or(ptr::null(), |t| t as *const _),
            audio_inputs: if in_buffers.is_empty() {
                ptr::null()
            } else {
                in_buffers.as_ptr()
            },
            audio_outputs: if out_buffers.is_empty() {
                ptr::null_mut()
            } else {
                out_buffers.as_mut_ptr()
            },
            audio_inputs_count: in_buffers.len() as u32,
            audio_outputs_count: out_buffers.len() as u32,
            in_events: &in_events,
            out_events: &out_events,
        };
        // SAFETY: `process` and every buffer and event list it points at live until the call
        // returns; the plugin is active and processing.
        output.status = unsafe { ((*self.plugin).process.unwrap())(self.plugin, &process) };
        self.steady_time += frames as i64;
        for (narrow, wide) in out_channels.iter_mut().zip(&out_wide) {
            for (narrow, wide) in narrow.iter_mut().zip(wide) {
                for (x, &y) in narrow.iter_mut().zip(wide) {
                    *x = y as f32;
                }
            }
        }
        output.audio = out_channels.first().cloned().unwrap_or_default();
        output.ports = out_channels;
        output.sysex_scratch = Vec::new();
        output
    }
}
