//! The stream: an IOProc on the device and the state it renders with.

use std::ffi::c_void;
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::atomic::Ordering;

use nova_format_runtime::clock::ticks_to_nanos;
use nova_format_runtime::guard;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioObjectID, kAudioDeviceProcessorOverload,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyIOThreadOSWorkgroup,
    kAudioDevicePropertyNominalSampleRate, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp, AudioTimeStampFlags};

use super::aggregate::Aggregate;
use super::listen::{Listeners, WatchedStream};
use super::property::{
    configure, default_device, device_by_uid, get, get_string, latency, os_error, settle,
    stream_channels, streams_are_float32,
};
use super::{OSStatus, os_release};
use crate::{
    AudioApi, AudioError, AudioResult, BlockTime, DuplexBlock, DuplexCallback, EventSink,
    OpenError, Stream, StreamConfig, StreamInfo, pieces,
};

/// The IOProc's state: the callback and the buffers it is given.
pub(super) struct IoState {
    callback: Box<dyn DuplexCallback>,
    input: Vec<Vec<f32>>,
    output: Vec<Vec<f32>>,
    /// Which of the HAL's input and output buffers are the opened devices'.
    input_layout: StreamLayout,
    output_layout: StreamLayout,
    position: u64,
    /// At the stream's sample rate: places the pieces of a long cycle in time.
    nanos_per_frame: f64,
}

impl IoState {
    /// One IOProc call. Blocks longer than the buffers (a device that grew its period) go
    /// through in pieces.
    ///
    /// # Safety
    ///
    /// The lists are the HAL's for this call.
    unsafe fn render(
        &mut self,
        input: &AudioBufferList,
        input_time: &AudioTimeStamp,
        output: &mut AudioBufferList,
        output_time: &AudioTimeStamp,
    ) {
        // SAFETY: as the caller promises.
        let in_buffers = unsafe { buffers(input) };
        // SAFETY: as above.
        let out_buffers = unsafe { buffers_mut(output) };
        let frames = frames_of(out_buffers)
            .or_else(|| frames_of(in_buffers))
            .unwrap_or(0);
        let capacity = self
            .output
            .first()
            .or(self.input.first())
            .map_or(0, Vec::len);
        let time = if input_time.mFlags.0 & AudioTimeStampFlags::HostTimeValid.0 != 0
            && !in_buffers.is_empty()
        {
            input_time.mHostTime
        } else {
            output_time.mHostTime
        };
        for (done, count) in pieces(frames, capacity) {
            deinterleave(in_buffers, &self.input_layout, &mut self.input, done, count);
            for channel in &mut self.output {
                channel[..count].fill(0.0);
            }
            self.callback.process(DuplexBlock {
                frames: count,
                input: &self.input,
                output: &mut self.output,
                time: BlockTime {
                    host_time_ns: ticks_to_nanos(time)
                        + (done as f64 * self.nanos_per_frame) as u64,
                    sample_position: self.position,
                },
            });
            interleave(&self.output, &self.output_layout, out_buffers, done, count);
            self.position += count as u64;
        }
    }
}

/// One direction's streams on the device the IOProc runs on, and which of them are the
/// opened device's.
///
/// An aggregate lists its sub-devices' streams in sub-device order, the output device's
/// first: the input device's input streams follow any input streams the output device has,
/// and any output streams the input device has follow the output device's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StreamLayout {
    /// Channels of each stream, in the HAL's order.
    widths: Vec<u32>,
    /// The opened device's streams among them.
    own: Range<usize>,
}

impl StreamLayout {
    /// Every stream of a device opened on its own.
    pub(super) fn whole(widths: Vec<u32>) -> Self {
        let own = 0..widths.len();
        Self { widths, own }
    }

    /// The streams `own` inside an aggregate listing `aggregate`: the `before` streams of
    /// the sub-device ahead of it, `own`, then the `after` streams of the one behind it.
    /// `None` while the aggregate doesn't list exactly those (it is still coming up).
    pub(super) fn within(
        aggregate: &[u32],
        before: &[u32],
        own: &[u32],
        after: &[u32],
    ) -> Option<Self> {
        let start = before.len();
        let end = start + own.len();
        let matches = aggregate.len() == end + after.len()
            && aggregate[..start] == *before
            && aggregate[start..end] == *own
            && aggregate[end..] == *after;
        matches.then(|| Self {
            widths: aggregate.to_vec(),
            own: start..end,
        })
    }

    /// Channels of the opened device's streams.
    pub(super) fn channels(&self) -> u32 {
        self.widths[self.own.clone()].iter().sum()
    }
}

/// # Safety
///
/// `list` is a live buffer list with `mNumberBuffers` entries.
pub(super) unsafe fn buffers(list: &AudioBufferList) -> &[AudioBuffer] {
    // SAFETY: as the caller promises.
    unsafe { std::slice::from_raw_parts(list.mBuffers.as_ptr(), list.mNumberBuffers as usize) }
}

/// # Safety
///
/// As [`buffers`].
pub(super) unsafe fn buffers_mut(list: &mut AudioBufferList) -> &mut [AudioBuffer] {
    // SAFETY: as the caller promises.
    unsafe {
        std::slice::from_raw_parts_mut(list.mBuffers.as_mut_ptr(), list.mNumberBuffers as usize)
    }
}

pub(super) fn frames_of(buffers: &[AudioBuffer]) -> Option<usize> {
    buffers
        .iter()
        .find(|buffer| buffer.mNumberChannels > 0 && !buffer.mData.is_null())
        .map(|buffer| buffer.mDataByteSize as usize / (4 * buffer.mNumberChannels as usize))
}

/// Copies `count` frames from `offset` of the opened device's interleaved input buffers
/// into the callback's channels. Device channels past what the stream opened are skipped;
/// channels no buffer fills are silent.
pub(super) fn deinterleave(
    buffers: &[AudioBuffer],
    layout: &StreamLayout,
    channels: &mut [Vec<f32>],
    offset: usize,
    count: usize,
) {
    let mut first = 0usize;
    let own = buffers.get(layout.own.clone()).unwrap_or_default();
    for (buffer, &width) in own.iter().zip(&layout.widths[layout.own.clone()]) {
        let width = width as usize;
        let samples = buffer.mDataByteSize as usize / 4;
        if !buffer.mData.is_null() && width > 0 && samples >= (offset + count) * width {
            // SAFETY: the HAL's buffer of `samples` floats, checked to hold the range.
            let data = unsafe { std::slice::from_raw_parts(buffer.mData.cast::<f32>(), samples) };
            for channel in 0..width {
                if let Some(target) = channels.get_mut(first + channel) {
                    for (frame, sample) in target[..count].iter_mut().enumerate() {
                        *sample = data[(offset + frame) * width + channel];
                    }
                }
            }
        } else {
            for channel in channels.iter_mut().skip(first).take(width) {
                channel[..count].fill(0.0);
            }
        }
        first += width;
    }
    for channel in channels.iter_mut().skip(first) {
        channel[..count].fill(0.0);
    }
}

/// Copies `count` frames of the callback's channels into the opened device's interleaved
/// output buffers at `offset`; device channels the stream didn't open, and the streams of
/// another sub-device, get silence.
pub(super) fn interleave(
    channels: &[Vec<f32>],
    layout: &StreamLayout,
    buffers: &mut [AudioBuffer],
    offset: usize,
    count: usize,
) {
    let mut first = 0usize;
    for (index, (buffer, &width)) in buffers.iter_mut().zip(&layout.widths).enumerate() {
        let width = width as usize;
        let samples = buffer.mDataByteSize as usize / 4;
        if !buffer.mData.is_null() && width > 0 && samples >= (offset + count) * width {
            let own = layout.own.contains(&index);
            // SAFETY: the HAL's buffer of `samples` floats, checked to hold the range.
            let data =
                unsafe { std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), samples) };
            for channel in 0..width {
                match channels.get(first + channel).filter(|_| own) {
                    Some(source) => {
                        for (frame, sample) in source[..count].iter().enumerate() {
                            data[(offset + frame) * width + channel] = *sample;
                        }
                    }
                    None => {
                        for frame in 0..count {
                            data[(offset + frame) * width + channel] = 0.0;
                        }
                    }
                }
            }
        }
        if layout.own.contains(&index) {
            first += width;
        }
    }
}

pub(super) unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    output_time: NonNull<AudioTimeStamp>,
    client: *mut c_void,
) -> OSStatus {
    // SAFETY: the state registered with this IOProc, owned by the stream until the IOProc
    // is destroyed; the HAL calls it from one thread at a time.
    let state = unsafe { &mut *client.cast::<IoState>() };
    // The callback has its own guard (`crate::guarded`); this one keeps a panic in the
    // framing around it out of the HAL's IO thread.
    guard("the CoreAudio IOProc", (), || {
        // SAFETY: the HAL's lists and times for this cycle.
        unsafe {
            state.render(
                input.as_ref(),
                input_time.as_ref(),
                &mut *output.as_ptr(),
                output_time.as_ref(),
            )
        };
    });
    0
}

pub(super) struct CoreAudioStream {
    info: StreamInfo,
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    state: *mut IoState,
    listeners: Option<Listeners>,
    aggregate: Option<Aggregate>,
    running: bool,
}

// SAFETY: the IO state is touched by the HAL's IO thread only between start and stop, and
// by the owner only after the IOProc is stopped and destroyed.
unsafe impl Send for CoreAudioStream {}

impl CoreAudioStream {
    pub(super) fn open(
        config: &StreamConfig,
        mut callback: Box<dyn DuplexCallback>,
        events: EventSink,
    ) -> Result<Self, OpenError> {
        let resolve = |wanted: &Option<String>,
                       default: u32|
         -> AudioResult<Option<(AudioObjectID, String)>> {
            let device = match wanted {
                Some(uid) => device_by_uid(uid)?,
                None => match default_device(default) {
                    Some(device) => device,
                    None => return Ok(None),
                },
            };
            let uid = get_string(device, kAudioDevicePropertyDeviceUID)
                .ok_or_else(|| AudioError::NoSuchDevice(format!("{device}")))?;
            Ok(Some((device, uid)))
        };
        let input = if config.input_channels > 0 {
            match resolve(
                &config.input_device,
                kAudioHardwarePropertyDefaultInputDevice,
            ) {
                Ok(device) => device,
                Err(error) => return Err((error, callback)),
            }
        } else {
            None
        };
        let output = if config.output_channels > 0 {
            match resolve(
                &config.output_device,
                kAudioHardwarePropertyDefaultOutputDevice,
            ) {
                Ok(device) => device,
                Err(error) => return Err((error, callback)),
            }
        } else {
            None
        };
        let in_scope = kAudioObjectPropertyScopeInput;
        let out_scope = kAudioObjectPropertyScopeOutput;
        let input = input.filter(|(device, _)| !stream_channels(*device, in_scope).is_empty());
        let output = output.filter(|(device, _)| !stream_channels(*device, out_scope).is_empty());

        let (device, aggregate, input_layout, output_layout) = match (&input, &output) {
            (None, None) => {
                return Err((
                    AudioError::Unsupported("no input or output device to open".into()),
                    callback,
                ));
            }
            (Some((input, input_uid)), Some((output, output_uid))) if input != output => {
                let name = config.client_name.clone().unwrap_or_else(crate::app_name);
                let aggregate = match Aggregate::create(&name, input_uid, output_uid) {
                    Ok(aggregate) => aggregate,
                    Err(error) => return Err((error, callback)),
                };
                // The output device is the aggregate's first sub-device (`Aggregate::create`).
                let (output_inputs, output_outputs) = (
                    stream_channels(*output, in_scope),
                    stream_channels(*output, out_scope),
                );
                let (input_inputs, input_outputs) = (
                    stream_channels(*input, in_scope),
                    stream_channels(*input, out_scope),
                );
                let id = aggregate.0;
                let layouts = || {
                    let inputs = stream_channels(id, in_scope);
                    let outputs = stream_channels(id, out_scope);
                    Some((
                        StreamLayout::within(&inputs, &output_inputs, &input_inputs, &[])?,
                        StreamLayout::within(&outputs, &[], &output_outputs, &input_outputs)?,
                    ))
                };
                let mut joined = None;
                settle(|| {
                    joined = layouts();
                    joined.is_some()
                });
                let Some((input_layout, output_layout)) = joined else {
                    return Err((
                        AudioError::Unsupported("the joined device didn't come up".into()),
                        callback,
                    ));
                };
                (id, Some(aggregate), input_layout, output_layout)
            }
            (Some((device, _)), _) | (None, Some((device, _))) => {
                let layout = |used: bool, scope| {
                    if used {
                        StreamLayout::whole(stream_channels(*device, scope))
                    } else {
                        StreamLayout::default()
                    }
                };
                (
                    *device,
                    None,
                    layout(input.is_some(), in_scope),
                    layout(output.is_some(), out_scope),
                )
            }
        };

        if let Err(error) = configure(device, config) {
            return Err((error, callback));
        }
        let global = kAudioObjectPropertyScopeGlobal;
        let sample_rate = get::<f64>(device, kAudioDevicePropertyNominalSampleRate, global)
            .map_or(config.sample_rate, |rate| rate.round() as u32);
        let period = get::<u32>(device, kAudioDevicePropertyBufferFrameSize, global)
            .unwrap_or(config.period);
        for (layout, scope) in [(&input_layout, in_scope), (&output_layout, out_scope)] {
            if layout.channels() > 0 && !streams_are_float32(device, scope) {
                return Err((
                    AudioError::Unsupported("the device doesn't give 32-bit float samples".into()),
                    callback,
                ));
            }
        }
        let input_channels = config.input_channels.min(input_layout.channels());
        let output_channels = config.output_channels.min(output_layout.channels());
        let info = StreamInfo {
            api: AudioApi::CoreAudio,
            input_device: input.as_ref().map(|(_, uid)| uid.clone()),
            output_device: output.as_ref().map(|(_, uid)| uid.clone()),
            sample_rate,
            period,
            input_channels,
            output_channels,
            input_latency: if input.is_some() {
                latency(device, in_scope)
            } else {
                0
            },
            output_latency: if output.is_some() {
                latency(device, out_scope)
            } else {
                0
            },
            share_mode: None,
            joined_devices: aggregate.is_some(),
            unsynced_devices: false,
        };
        callback.prepare(&info);

        // Room for the period and then some, so a device that grows its period mid-stream
        // is served in pieces rather than refused.
        let capacity = (period as usize).max(1) * 2;
        let state = Box::into_raw(Box::new(IoState {
            callback,
            input: vec![vec![0.0; capacity]; input_channels as usize],
            output: vec![vec![0.0; capacity]; output_channels as usize],
            input_layout,
            output_layout,
            position: 0,
            nanos_per_frame: 1e9 / f64::from(sample_rate.max(1)),
        }));
        let mut stream = Self {
            info,
            device,
            proc_id: None,
            state,
            listeners: None,
            aggregate,
            running: false,
        };
        let fail = |stream: Self, error: AudioError| -> OpenError {
            let callback = stream.stop();
            (error, callback)
        };

        let mut proc_id: AudioDeviceIOProcID = None;
        // SAFETY: the state outlives the IOProc (destroyed in `stop` before it is freed).
        let status = unsafe {
            AudioDeviceCreateIOProcID(
                device,
                Some(io_proc),
                state.cast(),
                NonNull::from(&mut proc_id),
            )
        };
        if status != 0 || proc_id.is_none() {
            return Err(fail(
                stream,
                os_error("registering the audio callback", status),
            ));
        }
        stream.proc_id = proc_id;

        let mut watched = vec![
            (device, kAudioDeviceProcessorOverload),
            (device, kAudioDevicePropertyNominalSampleRate),
        ];
        let device_uids = stream_devices(input.as_ref(), output.as_ref());
        for (id, _) in &device_uids {
            watched.push((*id, kAudioDevicePropertyDeviceIsAlive));
        }
        if stream.aggregate.is_some() {
            watched.push((device, kAudioDevicePropertyDeviceIsAlive));
        }
        match Listeners::new(
            events,
            Some(WatchedStream {
                sample_rate: stream.info.sample_rate,
                device_uids,
            }),
            watched,
        ) {
            Ok(listeners) => stream.listeners = Some(listeners),
            Err(error) => return Err(fail(stream, error)),
        }

        // SAFETY: the IOProc just registered.
        let status = unsafe { AudioDeviceStart(device, stream.proc_id) };
        if status != 0 {
            return Err(fail(stream, os_error("starting the audio device", status)));
        }
        stream.running = true;
        Ok(stream)
    }

    /// Stops and unregisters the IOProc, removes the listeners and the aggregate, and
    /// returns the callback.
    fn stop(mut self) -> Box<dyn DuplexCallback> {
        self.teardown();
        // SAFETY: allocated in `open`; the IOProc that used it is destroyed.
        let state = unsafe { Box::from_raw(self.state) };
        self.state = std::ptr::null_mut();
        state.callback
    }

    fn teardown(&mut self) {
        if self.running {
            // SAFETY: the running IOProc. Returns once the IOProc has stopped, since this
            // isn't the IO thread.
            unsafe { AudioDeviceStop(self.device, self.proc_id) };
            self.running = false;
        }
        if self.proc_id.is_some() {
            // SAFETY: the registered IOProc, stopped.
            unsafe { AudioDeviceDestroyIOProcID(self.device, self.proc_id) };
            self.proc_id = None;
        }
        self.listeners = None;
        self.aggregate = None;
    }
}

/// The stream's devices, each once: a device opened for input and output is watched once,
/// so its loss is reported once.
fn stream_devices(
    input: Option<&(AudioObjectID, String)>,
    output: Option<&(AudioObjectID, String)>,
) -> Vec<(AudioObjectID, String)> {
    let mut devices: Vec<(AudioObjectID, String)> = Vec::new();
    for (id, uid) in input.into_iter().chain(output) {
        if !devices.iter().any(|(seen, _)| seen == id) {
            devices.push((*id, uid.clone()));
        }
    }
    devices
}

impl Stream for CoreAudioStream {
    fn info(&self) -> &StreamInfo {
        &self.info
    }

    fn xruns(&self) -> u64 {
        self.listeners.as_ref().map_or(0, |listeners| {
            listeners.context().xruns.load(Ordering::Relaxed)
        })
    }

    fn workgroup(&self) -> Option<nova_plugin_api::AudioWorkgroup> {
        let raw: *mut c_void = get(
            self.device,
            kAudioDevicePropertyIOThreadOSWorkgroup,
            kAudioObjectPropertyScopeGlobal,
        )
        .ok()?;
        // SAFETY: CoreAudio returns the IO thread's workgroup retained (or null).
        let workgroup = unsafe { nova_plugin_api::AudioWorkgroup::retain_raw(raw) };
        if !raw.is_null() {
            // SAFETY: the reference the property handed over; `workgroup` holds its own.
            unsafe { os_release(raw) };
        }
        workgroup
    }

    fn close(self: Box<Self>) -> Box<dyn DuplexCallback> {
        (*self).stop()
    }
}

impl Drop for CoreAudioStream {
    fn drop(&mut self) {
        if self.state.is_null() {
            return;
        }
        self.teardown();
        // SAFETY: allocated in `open`, not yet freed (`stop` nulls it), IOProc destroyed.
        drop(unsafe { Box::from_raw(self.state) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaved_streams_map_to_channels_in_order() {
        // Two streams: stereo, then mono.
        let mut first = [1.0f32, 2.0, 3.0, 4.0];
        let mut second = [5.0f32, 6.0];
        let buffers = [
            AudioBuffer {
                mNumberChannels: 2,
                mDataByteSize: 16,
                mData: first.as_mut_ptr().cast(),
            },
            AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: 8,
                mData: second.as_mut_ptr().cast(),
            },
        ];
        let mut channels = vec![vec![0.0; 2]; 3];
        deinterleave(
            &buffers,
            &StreamLayout::whole(vec![2, 1]),
            &mut channels,
            0,
            2,
        );
        assert_eq!(
            channels,
            vec![vec![1.0, 3.0], vec![2.0, 4.0], vec![5.0, 6.0]]
        );

        // Only two channels opened: the mono stream's channel is filled with silence.
        let mut out_first = [9.0f32; 4];
        let mut out_second = [9.0f32; 2];
        let mut out = [
            AudioBuffer {
                mNumberChannels: 2,
                mDataByteSize: 16,
                mData: out_first.as_mut_ptr().cast(),
            },
            AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: 8,
                mData: out_second.as_mut_ptr().cast(),
            },
        ];
        interleave(
            &[vec![0.1, 0.2], vec![0.3, 0.4]],
            &StreamLayout::whole(vec![2, 1]),
            &mut out,
            0,
            2,
        );
        assert_eq!(out_first, [0.1, 0.3, 0.2, 0.4]);
        assert_eq!(out_second, [0.0, 0.0]);
    }

    /// Records each block's length, time and position.
    struct Times(std::sync::Arc<std::sync::Mutex<Vec<(usize, u64, u64)>>>);

    impl DuplexCallback for Times {
        fn prepare(&mut self, _info: &StreamInfo) {}

        fn process(&mut self, block: DuplexBlock<'_>) {
            let time = block.time;
            self.0
                .lock()
                .unwrap()
                .push((block.frames, time.host_time_ns, time.sample_position));
        }
    }

    #[test]
    fn each_piece_of_a_long_cycle_has_its_own_time() {
        let blocks = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        // Buffers of 4 frames at 1000 Hz: a frame is a millisecond.
        let mut state = IoState {
            callback: Box::new(Times(blocks.clone())),
            input: Vec::new(),
            output: vec![vec![0.0; 4]],
            input_layout: StreamLayout::default(),
            output_layout: StreamLayout::whole(vec![1]),
            position: 0,
            nanos_per_frame: 1e9 / 1000.0,
        };
        // A cycle of 10 frames: the device's period grew past the buffers.
        let mut samples = [0.0f32; 10];
        let mut output = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: 40,
                mData: samples.as_mut_ptr().cast(),
            }],
        };
        let input = AudioBufferList {
            mNumberBuffers: 0,
            mBuffers: [AudioBuffer {
                mNumberChannels: 0,
                mDataByteSize: 0,
                mData: std::ptr::null_mut(),
            }],
        };
        // SAFETY: plain data for which all zeroes is a valid value: host time 0.
        let time: AudioTimeStamp = unsafe { std::mem::zeroed() };
        // SAFETY: live lists whose buffer counts match their arrays.
        unsafe { state.render(&input, &time, &mut output, &time) };
        assert_eq!(
            *blocks.lock().unwrap(),
            [(4, 0, 0), (4, 4_000_000, 4), (2, 8_000_000, 8)]
        );
    }

    #[test]
    fn a_short_buffer_is_read_as_silence() {
        let mut data = [1.0f32; 2];
        let buffers = [AudioBuffer {
            mNumberChannels: 2,
            mDataByteSize: 8,
            mData: data.as_mut_ptr().cast(),
        }];
        let mut channels = vec![vec![7.0; 4]; 2];
        deinterleave(&buffers, &StreamLayout::whole(vec![2]), &mut channels, 0, 4);
        assert!(
            channels
                .iter()
                .all(|channel| channel.iter().all(|s| *s == 0.0))
        );
    }

    fn buffer(data: &mut [f32], channels: u32) -> AudioBuffer {
        AudioBuffer {
            mNumberChannels: channels,
            mDataByteSize: (data.len() * 4) as u32,
            mData: data.as_mut_ptr().cast(),
        }
    }

    #[test]
    fn a_joined_input_is_read_from_the_input_device_s_streams() {
        // The output device has a stereo input of its own, listed first; the input device
        // has one mono stream after it.
        let layout = StreamLayout::within(&[2, 1], &[2], &[1], &[]).unwrap();
        assert_eq!(layout.channels(), 1);
        let mut output_device_input = [9.0f32; 4];
        let mut input_device_input = [1.0f32, 2.0];
        let buffers = [
            buffer(&mut output_device_input, 2),
            buffer(&mut input_device_input, 1),
        ];
        let mut channels = vec![vec![0.0; 2]];
        deinterleave(&buffers, &layout, &mut channels, 0, 2);
        assert_eq!(channels, vec![vec![1.0, 2.0]]);
    }

    #[test]
    fn a_joined_output_writes_the_output_device_and_silences_the_input_device() {
        // The output device's stereo stream, then a stereo output of the input device's.
        let layout = StreamLayout::within(&[2, 2], &[], &[2], &[2]).unwrap();
        assert_eq!(layout.channels(), 2);
        let mut output_device = [9.0f32; 4];
        let mut input_device = [9.0f32; 4];
        let mut buffers = [buffer(&mut output_device, 2), buffer(&mut input_device, 2)];
        // Four channels asked for: only the output device's two are the stream's.
        interleave(
            &[vec![0.1, 0.2], vec![0.3, 0.4], vec![0.5; 2], vec![0.6; 2]],
            &layout,
            &mut buffers,
            0,
            2,
        );
        assert_eq!(output_device, [0.1, 0.3, 0.2, 0.4]);
        assert_eq!(input_device, [0.0; 4]);
    }

    #[test]
    fn a_joined_layout_waits_for_every_sub_device_s_streams() {
        // Still coming up: the input device's stream isn't listed yet.
        assert_eq!(StreamLayout::within(&[2], &[2], &[1], &[]), None);
        // Listed, but not what the devices have.
        assert_eq!(StreamLayout::within(&[2, 2], &[2], &[1], &[]), None);
        assert_eq!(
            StreamLayout::within(&[2, 1], &[2], &[1], &[]),
            Some(StreamLayout {
                widths: vec![2, 1],
                own: 1..2,
            })
        );
    }

    #[test]
    fn missing_input_buffers_read_as_silence() {
        let mut channels = vec![vec![7.0; 2]; 2];
        deinterleave(&[], &StreamLayout::whole(vec![2]), &mut channels, 0, 2);
        assert_eq!(channels, vec![vec![0.0; 2]; 2]);
    }

    #[test]
    fn a_device_opened_for_input_and_output_is_watched_once() {
        let device = (7, "uid".to_owned());
        assert_eq!(
            stream_devices(Some(&device), Some(&device)),
            vec![device.clone()]
        );
        let other = (8, "other".to_owned());
        assert_eq!(
            stream_devices(Some(&device), Some(&other)),
            vec![device, other]
        );
    }
}
