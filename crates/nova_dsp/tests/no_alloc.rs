//! Every unit's per-sample and per-block processing runs without allocating.

use nova_alloc_check::{CheckingAllocator, assert_no_alloc};
use nova_dsp::chain::{Bias, Bypassable, Duplicator, Gain, Map, Processor, RampedGain};
use nova_dsp::simd::F32x4;
use nova_dsp::source::{
    ChannelRemapSource, MemorySource, MixerSource, ProcessorSource, ResamplingSource, Source,
    ToneSource,
};
use nova_dsp::*;

#[global_allocator]
static ALLOCATOR: CheckingAllocator = CheckingAllocator;

#[test]
fn a_voice_through_filters_dynamics_oversampling_and_convolution_never_allocates() {
    let sr = 48_000.0;
    let mut biquad = Biquad::new(BiquadKind::Peak { gain_db: 3.0 }, 1_000.0, 1.0, sr);
    let mut svf = Svf::new(1_000.0, 2.0, sr);
    let mut one_pole = OnePole::new(500.0, sr);
    let mut dc = DcBlocker::new(sr);
    let mut delay = DelayLine::new(4_800);
    let mut osc = Oscillator::new(Waveform::Saw);
    let mut lfo = Lfo::new(LfoShape::SampleAndHold);
    let mut noise = Noise::new(3);
    let mut adsr = Adsr::default();
    let mut follower = EnvelopeFollower::rms(5.0, 50.0, sr);
    let mut compressor = Compressor::new(sr);
    let mut oversampler = Oversampler::new(3, 512);
    let mut convolver = Convolver::new(&[0.5; 2_000], 128);
    let mut block = vec![0.1_f32; 512];
    osc.set_frequency(110.0, sr);
    lfo.set_rate(3.0, sr);
    adsr.set(5.0, 50.0, 0.5, 200.0, sr);
    adsr.note_on();
    assert_no_alloc(|| {
        for _ in 0..20 {
            for sample in block.iter_mut() {
                svf.set(800.0 + 400.0 * lfo.next_sample(), 2.0, sr);
                let x = osc.next_sample() * adsr.next_sample() + noise.next_sample() * 0.01;
                let y = svf.process_sample(biquad.process_sample(x), SvfMode::LowPass);
                delay.push(y);
                let wet = delay.read_hermite(240.5) + one_pole.low_pass(y);
                let gain = compressor.next_gain(follower.process_sample(wet));
                *sample = dc.process_sample(soft_clip::tanh(wet * gain));
            }
            oversampler.process_block(&mut block, |high| {
                for sample in high {
                    *sample = soft_clip::cubic(*sample * 2.0);
                }
            });
            biquad.process_block(&mut block);
            convolver.process_block(&mut block);
        }
    });
    assert!(block.iter().all(|sample| sample.is_finite()));
}

#[test]
fn filters_spectral_units_dynamics_and_effects_never_allocate() {
    let sr = 48_000.0;
    let mut ladder = Ladder::new(LadderMode::LowPass24, 1_000.0, 0.9, sr);
    ladder.set_drive(1.5);
    let mut crossover = LinkwitzRiley::new(500.0, sr);
    let mut fir = Fir::new(
        &fir::low_pass(
            5_000.0,
            sr,
            FirLength::Kaiser {
                transition_hz: 1_000.0,
                attenuation_db: 60.0,
            },
        ),
        512,
    );
    let mut fft = Fft::new(1_024);
    let mut spectrum = fft.make_spectrum();
    let mut magnitudes = vec![0.0; fft.bins()];
    let mut stft = Stft::new(1_024, 256, Window::Hann);
    let mut gate = NoiseGate::new(NoiseGateSettings::default(), sr);
    let mut limiter = Limiter::new(2.0, sr, 512, true);
    let mut chorus = Chorus::new(sr);
    let mut phaser = Phaser::new(sr);
    let mut reverb = Reverb::new(sr);
    let saw: Vec<f32> = (0..600).map(|n| n as f32 / 300.0 - 1.0).collect();
    let table = Wavetable::new(&saw);
    let mut wavetable = WavetableOscillator::new();
    let mut mixer = DryWetMixer::new(1_024, 512, MixCurve::EqualPower);
    mixer.set_latency(limiter.latency());
    mixer.set_mix(0.7);
    let mut convolver = Convolver::new(&vec![0.01; 30_000], 64);
    let mut left = vec![0.0_f32; 512];
    let mut right = vec![0.0_f32; 512];
    let mut window = vec![0.0_f32; 1_024];
    assert_no_alloc(|| {
        for round in 0..40 {
            for (n, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
                ladder.set_cutoff(200.0 + 50.0 * (n % 64) as f32, sr);
                wavetable.set_frequency(55.0 * (1 + round % 8) as f32, sr);
                let x = wavetable.next_sample(&table);
                let (low, high) = crossover.split(ladder.process_sample(x));
                *l = (low + high) * gate.next_gain(x);
                *r = fir.process_sample(*l);
            }
            fir.process_block(&mut left);
            mixer.push_dry(&left);
            stft.process_block(&mut left, |bins| bins[0] = Complex32::new(0.0, 0.0));
            fft.forward(&window, &mut spectrum);
            fft::magnitudes(&spectrum, &mut magnitudes);
            fft.inverse(&spectrum, &mut window);
            Window::Hann.fill_periodic(&mut window);
            chorus.set_depth(0.3);
            chorus.process_stereo(&mut left, &mut right);
            phaser.set_center_frequency(800.0);
            phaser.process_stereo(&mut left, &mut right);
            reverb.set_room_size(0.7);
            reverb.process_stereo(&mut left, &mut right);
            convolver.process_block(&mut right);
            limiter.process_stereo(&mut left, &mut right);
            limiter.process_block(&mut right);
            mixer.mix_wet(&mut left);
            mixer.process_block(&mut right, |wet| wet.iter_mut().for_each(|x| *x *= 0.5));
        }
    });
    assert!(left.iter().chain(&right).all(|sample| sample.is_finite()));
}

#[test]
fn design_cascades_never_allocate_even_when_redesigned() {
    let sr = 48_000.0;
    let mut cascade = Cascade::new(Design::Butterworth { order: 8 }, Pass::LowPass, 1_000.0, sr);
    let mut block = vec![0.25_f32; 512];
    assert_no_alloc(|| {
        for round in 0..20 {
            let design = match round % 5 {
                0 => Design::Butterworth {
                    order: 1 + round % 8,
                },
                1 => Design::Chebyshev1 {
                    order: 1 + round % 8,
                    ripple_db: 0.5,
                },
                2 => Design::Chebyshev2 {
                    order: 1 + round % 8,
                    stopband_db: 60.0,
                },
                3 => Design::Elliptic {
                    order: 1 + round % 8,
                    ripple_db: 0.5,
                    stopband_db: 70.0,
                },
                _ => Design::LinkwitzRiley { order: 4 },
            };
            cascade.set(design, Pass::HighPass, 200.0 + 100.0 * round as f32, sr);
            cascade.process_block(&mut block);
            for sample in block.iter_mut() {
                *sample = cascade.process_sample(*sample) + 0.1;
            }
            let _ = cascade.magnitude(1_000.0, sr);
        }
    });
    assert!(block.iter().all(|sample| sample.is_finite()));
}

#[test]
fn sample_players_never_allocate() {
    let left: Vec<f32> = (0..10_000).map(|n| (n as f32 * 0.01).sin()).collect();
    let source = vec![left.clone(), left];
    let mut players = [
        SamplePlayer::new(Interpolation::Linear),
        SamplePlayer::new(Interpolation::Hermite),
        SamplePlayer::new(Interpolation::Sinc(Sinc::default())),
    ];
    let mut output = vec![vec![0.0_f32; 512]; 2];
    let mut frame = [0.0_f32; 2];
    assert_no_alloc(|| {
        for round in 0..20 {
            for player in &mut players {
                player.set_loop(Some(Loop {
                    start: 2_000,
                    end: 8_000,
                    crossfade: 500,
                }));
                player.set_ratio(0.5 + round as f32 * 0.2);
                if !player.is_playing() {
                    player.start(100.0);
                }
                player.fill(&source, &mut output);
                player.next_frame(&source, &mut frame);
                let _ = player.next_mono(&source[0]);
                let _ = interpolate::hermite(&source[0], 10.5);
                let _ = interpolate::linear(&source[0], 10.5);
            }
        }
    });
    assert!(output.iter().flatten().all(|sample| sample.is_finite()));
}

#[test]
fn iir_oversampling_chains_and_fast_math_never_allocate() {
    let mut oversampler = Oversampler::with_filter(3, 256, OversamplingFilter::Iir);
    let mut chain = (
        Gain::from_db(6.0),
        Map(nova_dsp::fast::tanh),
        Bypassable::new(Biquad::new(BiquadKind::LowPass, 5_000.0, 0.7, 48_000.0)),
    );
    let table = LookupTable::new(|x| x.sin(), -4.0, 4.0, 1_024);
    let mut block = vec![0.1_f32; 256];
    assert_no_alloc(|| {
        for _ in 0..10 {
            oversampler.process_block(&mut block, |up| chain.process_block(up));
            for sample in block.iter_mut() {
                *sample = table.get(*sample)
                    + nova_dsp::fast::sin(*sample) * nova_dsp::fast::exp2(-*sample);
            }
        }
    });
    assert!(block.iter().all(|x| x.is_finite()));
}

#[test]
fn oversampler_options_simd_lanes_and_stft_helpers_never_allocate() {
    let mut maximum = Oversampler::with_options(
        2,
        128,
        OversamplerOptions {
            filter: OversamplingFilter::Fir,
            quality: OversamplingQuality::Maximum,
            integer_latency: true,
        },
    );
    let mut mixed = Oversampler::from_stages(
        &[StageDesign {
            up: HalfBand::Equiripple {
                transition: 0.1,
                attenuation_db: 70.0,
            },
            down: HalfBand::Polyphase {
                transition: 0.1,
                attenuation_db: 60.0,
            },
        }],
        128,
        true,
    );
    let mut bypass = Oversampler::from_stages(&[], 128, true);
    let mut helper = StftHelper::new(2, 1, 256, 64, 1, Window::Hann);
    let mut fixed = FixedRate::new(
        2,
        44_100.0,
        48_000.0,
        128,
        Interpolation::Sinc(Sinc::default()),
    );
    let mut stereo = vec![vec![0.1_f32; 128]; 2];
    let key = vec![0.3_f32; 128];
    let mut lanes = Biquad4::splat(&Biquad::new(BiquadKind::LowPass, 2_000.0, 0.7, 48_000.0));
    let mut channels = vec![vec![0.1_f32; 128]; 4];
    let mut interleaved = vec![0.2_f32; 512];
    let mut svf4 = Svf4::new(1_000.0, 0.7, 48_000.0);
    let mut block = vec![0.1_f32; 128];
    let mut meters = 0.0;
    assert_no_alloc(|| {
        for _ in 0..10 {
            maximum.process_each(&mut block, |x| (2.0 * x).tanh());
            mixed.process_each(&mut block, |x| x * 0.9);
            bypass.process_each(&mut block, |x| x);
            lanes.process_channels(&mut channels);
            lanes.process_interleaved(&mut interleaved);
            svf4.set_lane(2, 3_000.0, 2.0, 48_000.0);
            svf4.process_channels(&mut channels, SvfMode::BandPass);
            simd::process_frames(&mut channels, |x| x * F32x4::splat(0.5));
            helper.process_channels(&mut stereo, |_, spectrum| spectrum[0] *= 0.5);
            helper.process_sidechain(&mut stereo, &[&key], |_, spectrum, sidechain| {
                spectrum[1] *= sidechain.channel(0)[1].norm().min(1.0);
            });
            helper.analyze(&stereo, |_, spectrum| meters += spectrum[2].re * 0.0);
            helper.set_size(128, 32);
            fixed.process_channels(&mut stereo, |inner| inner.apply_gain(0.9));
            meters += nova_dsp::fast::gain_to_db(0.5) * 0.0;
            let y = lanes.process_sample(F32x4::splat(0.5));
            meters += simd::peak(&block)
                + simd::min_max(&block).1
                + simd::sum_of_squares(&block) as f32
                + simd::dot(&block, &channels[0])
                + y.reduce_add();
        }
    });
    assert!(meters.is_finite() && block.iter().all(|x| x.is_finite()));
}

#[test]
fn buffers_converters_meters_and_resamplers_never_allocate() {
    let mut owned = AudioBuffer::new(2, 512);
    owned.set_size(2, 128);
    let mut host = vec![vec![0.25_f32; 512]; 2];
    let mut scratch = vec![0.0_f32; 512];
    let mut bytes = vec![0_u8; 512 * 3];
    let mut ints = vec![0_i32; 512];
    let meter = LoadMeasurer::new(48_000.0, 512);
    let mut interpolators = [
        Interpolator::new(Interpolation::ZeroOrderHold),
        Interpolator::new(Interpolation::Linear),
        Interpolator::new(Interpolation::Hermite),
        Interpolator::new(Interpolation::Lagrange),
        Interpolator::new(Interpolation::Sinc(Sinc::default())),
    ];
    let mut resampler = Resampler::new(Interpolation::Sinc(Sinc::default()), 4_096);
    resampler.set_rates(44_100.0, 48_000.0);
    let mut resampled = vec![0.0_f32; 600];
    assert_no_alloc(|| {
        for round in 0..20 {
            let _timer = meter.time_block(512);
            owned.set_size(2, 256 + round % 200);
            let mut view = AudioBlockMut::new(&mut host);
            owned.block_mut().copy_from(&view.as_block());
            owned.block_mut().apply_gain_ramp(1.0, 0.5);
            view.sub_block(10, 100).add_scaled_from(&owned.block(), 0.5);
            view.channels(1, 1).negate();
            view.clip(-1.0, 1.0);
            let _ = (view.peak(), view.rms(), view.min_max());
            buffer::copy_scaled(&mut scratch, &host[0], 0.5);
            buffer::add_with_ramp(&mut scratch, &host[1], 0.0, 1.0);
            buffer::clip(&mut scratch, -0.9, 0.9);
            convert::to_bytes(
                &scratch,
                &mut bytes,
                convert::PcmFormat::I24,
                convert::Endian::Big,
            );
            convert::from_bytes(
                &bytes,
                &mut scratch,
                convert::PcmFormat::I24,
                convert::Endian::Big,
            );
            convert::to_i24(&scratch, &mut ints);
            convert::from_i24(&ints, &mut scratch);
            for interpolator in &mut interpolators {
                interpolator.resample(1.3, &host[0], &mut scratch[..300]);
                interpolator.resample_adding(0.7, &host[1], &mut scratch[..300], 0.5);
            }
            resampler.push(&host[0][..441]);
            resampler.pull(&mut resampled);
        }
    });
    assert!(meter.load() >= 0.0 && scratch.iter().all(|x| x.is_finite()));
}

#[test]
fn convolution_swaps_panners_oscillators_and_sources_never_allocate() {
    let sr = 48_000.0;
    let mut convolution = Convolution::new(2, sr, 64, 256, 1_000);
    let loader = convolution.loader();
    loader.load(&[vec![0.5; 3_000], vec![0.25; 3_000]], IrOptions::default());
    let mut panner = Panner::new(PanRule::SineThreeHalves, sr);
    let mut tone = FnOscillator::new(f32::sin);
    tone.jump_to_frequency(220.0, sr);
    let mut phase = Phase::default();
    let mut tpt = FirstOrderTpt::new(FirstOrder::AllPass, 500.0, sr);
    let mut svf = Svf::new(1_000.0, 0.7, sr);
    let mut complex = ComplexFft::new(256);
    let mut spectrum = vec![Complex32::new(0.0, 0.0); 256];
    let mut real = Fft::new(256);
    let mut magnitudes = vec![0.0; real.bins()];
    let mut gain = RampedGain::new(1.0, 0.01, sr);
    let mut duplicator = Duplicator::new((Bias(0.01), Biquad::default()), 2);
    let mut adsr = Adsr::default();
    adsr.set(1.0, 10.0, 0.5, 20.0, sr);
    adsr.note_on();
    let mut cascade = design::Spec {
        pass_hz: 1_000.0,
        stop_hz: 3_000.0,
        ripple_db: 1.0,
        stopband_db: 40.0,
    }
    .cascade(design::Family::Elliptic, sr);
    let ramp =
        AudioBuffer::from_channels(vec![(0..4_000).map(|n| (n as f32 * 0.01).sin()).collect()]);
    let mut mixer = MixerSource::new(2);
    mixer.add(Box::new(ResamplingSource::new(
        MemorySource::new(ramp.clone(), true),
        2,
        Interpolation::Lagrange,
        4.0,
    )));
    mixer.add(Box::new(ProcessorSource::new(
        ToneSource::new(440.0, 0.1),
        Biquad::default(),
        2,
    )));
    mixer.add(Box::new(ChannelRemapSource::new(
        MemorySource::new(ramp, false),
        1,
        vec![Some(0), Some(0)],
    )));
    mixer.prepare(sr, 256);
    let mut left = vec![0.1_f32; 256];
    let mut right = vec![0.1_f32; 256];
    let mut rendered = vec![vec![0.0_f32; 256]; 2];
    assert_no_alloc(|| {
        for round in 0..20 {
            convolution.process_channels(&mut [&mut left[..], &mut right[..]]);
            panner.set_pan((round as f32 / 10.0) - 1.0);
            panner.process_stereo(&mut left, &mut right);
            for sample in left.iter_mut() {
                *sample = tpt.process_sample(*sample * 0.5 + tone.next_sample() * 0.1)
                    + phase.advance(0.1).sin() * 0.01;
            }
            svf.process_block(&mut right, SvfMode::Notch);
            cascade.process_block(&mut right);
            gain.set_gain(0.5 + round as f32 * 0.01);
            gain.process_block(&mut left);
            duplicator.process_channels(&mut [&mut left[..], &mut right[..]]);
            adsr.apply(&mut [&mut left[..], &mut right[..]]);
            for (n, bin) in spectrum.iter_mut().enumerate() {
                *bin = Complex32::new(left[n], right[n]);
            }
            complex.forward(&mut spectrum);
            complex.inverse(&mut spectrum);
            real.forward_magnitudes(&left, &mut magnitudes);
            Window::FlatTop.apply(&mut right);
            mixer.render(&mut AudioBlockMut::new(&mut rendered));
            let _ =
                nova_dsp::fast::tan(0.3) + nova_dsp::fast::exp(0.5) + nova_dsp::fast::ln_1p(0.5);
        }
    });
    assert!(!convolution.is_swapping() && loader.completed_swaps() == 1);
    assert!(loader.collect_garbage());
    assert!(
        left.iter()
            .chain(&right)
            .chain(rendered.iter().flatten())
            .all(|x| x.is_finite())
    );
}
