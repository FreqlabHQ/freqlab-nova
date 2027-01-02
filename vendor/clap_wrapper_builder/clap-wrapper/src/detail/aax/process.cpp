// wrapper does also include process.h

#include "wrapper.h"

#include "AAX_MIDIUtilities.h"
#include <cstring>

#include "../shared/midi_translation.h"
#include <algorithm>
#include <cmath>
#include <cstring>

namespace
{
// MIDI 1.0 channel-voice message length from the status byte: program change
// (0xC0) and channel pressure (0xD0) are 2 bytes, everything else 3.
uint32_t midi1CVLength(uint8_t status)
{
  const uint8_t hi = status & 0xF0;
  return (hi == 0xC0 || hi == 0xD0) ? 2 : 3;
}

// Pro Tools only routes a fixed set of channel-voice messages out of a plug-in
// (per AAX_IMIDINode::PostMIDIPacket docs): note on/off, poly & channel pressure,
// pitch bend, program change, and bank-select (controller #0). Everything else
// (other CCs, system messages, realtime) is dropped before it reaches the node.
bool proToolsAcceptsMidi1(uint8_t status, uint8_t data1)
{
  switch (status & 0xF0)
  {
    case 0x80:  // note off
    case 0x90:  // note on
    case 0xA0:  // poly key pressure
    case 0xC0:  // program change (no bank)
    case 0xD0:  // channel pressure
    case 0xE0:  // pitch bend
      return true;
    case 0xB0:  // control change: PT only accepts bank select (CC #0)
      return data1 == 0;
    default:
      return false;
  }
}
}  // namespace

void AAX_CALLBACK AAXWrapper_AlgorithmProcessProc(
    SAAX_Wrapper_AlgorithmicContext *const inInstancesBegin[], const void *inInstancesEnd)
{
  // processing instances
  SAAX_Wrapper_AlgorithmicContext *AAX_RESTRICT instance = inInstancesBegin[0];
  for (SAAX_Wrapper_AlgorithmicContext *const *walk = inInstancesBegin; walk < inInstancesEnd; ++walk)
  {
    instance = *walk;
    SAAX_Wrapper_PrivateData *data = instance->mPrivateData;
    auto *plug = data->wrapper;

    plug->process(instance);  // passes the context to the plugin which passes it to the ProcessAdapter
  }
}

void ClapAsAAX::process(SAAX_Wrapper_AlgorithmicContext *context)
{
  // try_lock, not lock: a restart holds this only to open or close the restart
  // window, and the render thread must not wait on another thread. A block that
  // would have had to wait renders silence instead, as does every block while
  // the plugin is being torn down and reactivated underneath this instance.
  std::unique_lock<ClapWrapper::detail::shared::SpinLock> processGuard(_processLock, std::try_to_lock);
  if (!processGuard.owns_lock() || _restarting)
  {
    silenceAllOutputs(context);
    return;
  }

  if (!_processAdapter) return;

  // CLAP forbids process() on a plugin that is not processing, which is where a
  // start_processing() that returned false leaves this wrapper. Pro Tools does
  // not clear the algorithm's output buffers between renders, so hand it silence
  // rather than whatever they happened to hold. The flush request stays pending:
  // no render is going to carry those events, so onIdle() still owes them.
  if (!_processing)
  {
    _processAdapter->silenceOutputs(context);
    return;
  }

  // abort any flush request
  _flushRequested.store(false);

  _processAdapter->setRecording(_isRecording.load());

  // process
  _processAdapter->process(context);
}

uint32_t AAXProcessAdapter::outputChannelCount() const
{
  // What silenceOutputs() clears: the main output stem and every aux output stem.
  return _totalOutChannels;
}

void ClapAsAAX::silenceAllOutputs(SAAX_Wrapper_AlgorithmicContext *context) const
{
  if (!context->mAudioOutputs || !context->mNumSamples) return;
  const size_t bytes = sizeof(float) * (size_t)*(context->mNumSamples);
  const auto channels = _outputChannelCount.load();
  for (uint32_t c = 0; c < channels; ++c)
  {
    if (context->mAudioOutputs[c]) memset(context->mAudioOutputs[c], 0, bytes);
  }
}

void AAXProcessAdapter::silenceOutputs(SAAX_Wrapper_AlgorithmicContext *context)
{
  postMeters(context, true);

  if (!context->mAudioOutputs || !context->mNumSamples || *(context->mNumSamples) <= 0) return;
  const size_t bytes = sizeof(float) * (size_t)*(context->mNumSamples);

  // Every channel of the AAX output stem and the aux output stems, whatever the
  // CLAP ports are. That includes the placeholder stem of a pure-MIDI CLAP,
  // which has no ports.
  for (uint32_t c = 0; c < _totalOutChannels; ++c)
  {
    if (context->mAudioOutputs[c]) memset(context->mAudioOutputs[c], 0, bytes);
  }
}

inline clap_beattime doubleToBeatTime(double t)
{
  return std::round(t * CLAP_BEATTIME_FACTOR);
}

inline clap_sectime doubleToSecTime(double t)
{
  return std::round(t * CLAP_SECTIME_FACTOR);
}

AAXProcessAdapter::~AAXProcessAdapter()
{
  delete[] _silent_input;
  delete[] _silent_output;
  delete[] _input_ports;
  delete[] _output_ports;
}

void AAXProcessAdapter::applyBusSetting(const clap_plugin_t *plugin, const char *buslayout,
                                        const clap_plugin_configurable_audio_ports_t *ext)
{
  if (ext)
  {
    // (1) convert buslayout to config
    // (2) apply setup to plugin
  }
}
void AAXProcessAdapter::setupProcessing(
    const clap_plugin_t *plugin, double samplerate, const clap_plugin_params_t *ext_param,
    const clap_plugin_audio_ports *ext_audio, Clap::IAutomation *automation,
    std::vector<clap_id> &gesturedparameters, ParamChangeQueue &inqueue,
    std::shared_ptr<AAXWrappedParameterInfo_t> bypassParameter, uint32_t midiportid, bool preferMIDI,
    bool midiInputNode, bool midiOutputNode, uint32_t placeholderInChannels,
    uint32_t placeholderOutChannels, const AAXProcessLayout &layout)
{
  _layout = layout;
  _mainInputPort = -1;
  _mainOutputPort = -1;
  _sidechainPort = -1;
  _plugin = plugin;
  _ext_param = ext_param;
  _automation = automation;
  _inqueue = &inqueue;
  // [Freqlab Nova] \see novaFeedSysEx()
  _novaSysExPartial.reserve(kNovaMaxSysExBytes);
  _novaSysExComplete.reserve(kNovaMaxSysExBytes);
  _novaSysExMessages.reserve(kNovaMaxSysExMessages);
  _gesturedparameters = &gesturedparameters;
  _bypassParameter = bypassParameter;
  _lastBypassState = -1;

  _midi_first_portid = midiportid;
  _midi_prefer_mididialect = preferMIDI;
  _midiInputNode = midiInputNode;
  _midiOutputNode = midiOutputNode;

  _placeholderInChannels = placeholderInChannels;
  _placeholderOutChannels = placeholderOutChannels;

  // other needed references like buffers, MIDINodes etc. are passed
  // via the SAAX_Wrapper_AlgorithmicContext to the process function
  // prepare the proc member

  // setup common transport. Set everything to zero and initialize header
  memset(&_transport, 0, sizeof(_transport));
  _transport.header = {
      sizeof(clap_event_transport_t), 0, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_TRANSPORT,
      0  // flags
  };

  // setting up event communication structures
  _in_events = {this, input_events_size, input_events_get};

  _out_events = {this, output_events_try_push};

  auto numinputs = ext_audio->count(_plugin, true);
  auto numoutputs = ext_audio->count(_plugin, false);

  LOGDETAIL(fmt::format("setting up audio for '{}' with {} inputs and {} outputs", _plugin->desc->name,
                        numinputs, numoutputs));

  // TODO: adapt to number of ports
  _input_ports = nullptr;
  if (numinputs > 0)
  {
    _input_ports = new clap_audio_buffer_t[numinputs];  // for each input bus
  }
  _output_ports = nullptr;
  if (numoutputs > 0)
  {
    _output_ports = new clap_audio_buffer_t[numoutputs];  // for each output bus
  }

  for (uint32_t i = 0; i < numinputs; ++i)
  {
    clap_audio_port_info_t info;
    if (ext_audio->get(_plugin, i, true, &info))
    {
      _input_ports[i] = {nullptr, nullptr, info.channel_count, 0, 0};
      LOGDETAIL(fmt::format("    IN port {} with {} channels", i, info.channel_count));
      if ((info.flags & CLAP_AUDIO_PORT_IS_MAIN) && _mainInputPort < 0 &&
          (int32_t)i != _layout.sidechainPort)
        _mainInputPort = (int32_t)i;
    }
    else
    {
      LOGDETAIL(fmt::format("input port info for port {} can not be requested", i));
      _input_ports[i] = {nullptr, nullptr, 0, 0, 0};
    }
  }
  for (uint32_t i = 0; i < numoutputs; ++i)
  {
    clap_audio_port_info_t info;
    if (ext_audio->get(_plugin, i, false, &info))
    {
      _output_ports[i] = {nullptr, nullptr, info.channel_count, 0, 0};
      LOGDETAIL(fmt::format("    OUT port {} with {} channels", i, info.channel_count));
      if ((info.flags & CLAP_AUDIO_PORT_IS_MAIN) && _mainOutputPort < 0) _mainOutputPort = (int32_t)i;
    }
    else
    {
      LOGDETAIL(fmt::format("input port info for port {} can not be requested", i));
      _output_ports[i] = {nullptr, nullptr, 0, 0, 0};
    }
  }

  // A plugin that flags no main port: its first port takes the main stem, which
  // is what it got before ports were told apart. The side-chain port never does
  // (an instrument's only input may be its side-chain).
  if (_layout.sidechainPort >= 0 && _layout.sidechainPort < (int32_t)numinputs)
    _sidechainPort = _layout.sidechainPort;
  if (_mainInputPort < 0)
  {
    for (uint32_t i = 0; i < numinputs; ++i)
    {
      if ((int32_t)i != _sidechainPort)
      {
        _mainInputPort = (int32_t)i;
        break;
      }
    }
  }
  if (_mainOutputPort < 0 && numoutputs > 0) _mainOutputPort = 0;

  // Inputs AAX has no stem for read silence; outputs it has no stem for write
  // to scratch buffers. The main ports are pointed at the AAX buffers in
  // routeAudio() each block. Allocated here, so the render never allocates.
  _silence.assign(gAAXMaxBlockSizeInSamples, 0.0f);
  _inputPointers.assign(numinputs, {});
  _outputPointers.assign(numoutputs, {});
  _outputScratch.assign(numoutputs, {});
  for (uint32_t i = 0; i < numinputs; ++i)
  {
    _inputPointers[i].assign(_input_ports[i].channel_count, _silence.data());
    _input_ports[i].data32 = _inputPointers[i].data();
  }
  // The aux output stems follow the main stem's channels in mAudioOutputs and
  // take the non-main output ports in order.
  _auxRoutes.clear();
  _totalOutChannels = _layout.aaxOutChannels;
  {
    std::vector<int32_t> others;
    for (uint32_t i = 0; i < numoutputs; ++i)
    {
      if ((int32_t)i != _mainOutputPort) others.push_back((int32_t)i);
    }
    for (const auto &aux : _layout.auxOutputs)
    {
      AuxRoute route;
      route.port = aux.ordinal < others.size() ? others[aux.ordinal] : -1;
      route.firstChannel = _totalOutChannels;
      route.channels = aux.channels;
      _totalOutChannels += aux.channels;
      _auxRoutes.push_back(route);
    }
  }

  std::vector<bool> written(_totalOutChannels, false);
  for (uint32_t i = 0; i < numoutputs; ++i)
  {
    const uint32_t channels = _output_ports[i].channel_count;
    _outputScratch[i].assign(channels, std::vector<float>(gAAXMaxBlockSizeInSamples, 0.0f));
    _outputPointers[i].resize(channels);
    for (uint32_t c = 0; c < channels; ++c) _outputPointers[i][c] = _outputScratch[i][c].data();
    _output_ports[i].data32 = _outputPointers[i].data();
    if ((int32_t)i == _mainOutputPort)
    {
      for (uint32_t c = 0; c < channels; ++c)
      {
        const uint32_t a = c < _layout.channelMapOut.size() ? _layout.channelMapOut[c] : c;
        if (a < written.size()) written[a] = true;
      }
    }
  }
  for (const auto &route : _auxRoutes)
  {
    if (route.port < 0) continue;
    const uint32_t channels = std::min(_output_ports[route.port].channel_count, route.channels);
    for (uint32_t c = 0; c < channels; ++c) written[route.firstChannel + c] = true;
  }
  // The placeholder stem of a pure-MIDI CLAP is written by its passthrough.
  for (uint32_t a = 0; a < _placeholderOutChannels && a < written.size(); ++a) written[a] = true;
  // A main output narrower than the stem, or an aux output without a port,
  // leaves AAX channels nobody writes.
  _unwrittenOutputs.clear();
  for (uint32_t a = 0; a < written.size(); ++a)
  {
    if (!written[a]) _unwrittenOutputs.push_back(a);
  }

  _meterValues = std::vector<std::atomic<float>>(_layout.meters.size());
  for (size_t k = 0; k < _layout.meters.size(); ++k)
    _meterValues[k].store(meterValue(_layout.meters[k], _layout.meters[k].defaultValue));

  // setup process structure
  _proc.steady_time = -1;  // change later
  _proc.frames_count =
      gAAXMaxBlockSizeInSamples;           // AAX usually uses 1024, may update during the process call
  _proc.transport = &_transport;           // point to transport field (updated during process call)
  _proc.audio_inputs_count = numinputs;    // TODO: update configuration accordingly
  _proc.audio_outputs_count = numoutputs;  // TODO: update configuration accordingly
  _proc.audio_inputs = _input_ports;
  _proc.audio_outputs = _output_ports;
  _proc.in_events = &_in_events;
  _proc.out_events = &_out_events;

  _samplerate = samplerate;

  _events.reserve(256);  // reserve enough  events for most things
  _eventindices.reserve(_events.capacity());
}

void AAXProcessAdapter::process(SAAX_Wrapper_AlgorithmicContext *context)
{
  // The silence and scratch buffers hold the longest block AAX Native renders
  // (AAX_eAudioBufferLengthNative_Max); anything longer is not a block AAX sends.
  if (!context->mNumSamples || *(context->mNumSamples) < 0 ||
      (uint32_t)*(context->mNumSamples) > gAAXMaxBlockSizeInSamples)
  {
    silenceOutputs(context);
    return;
  }

  // transport
  auto aax_transport = context->mTransportNode->GetTransport();

  // capture the MIDI output node for this cycle. enqueueOutputEvent() posts to
  // it directly while the plugin is inside _plugin->process() (the CLAP event
  // buffers are only guaranteed valid during that call). Reset afterwards.
  // Without a described output node the field points at placeholder private
  // data, and posting to it would call through garbage.
  _outputNode = _midiOutputNode ? context->mOutputNode : nullptr;

  // this clears the vectors (which do not resize to smaller)
  this->_events.clear();
  this->_eventindices.clear();

  // check transport
  // [Freqlab Nova] Read as Nova's own AAX backend reads it: the playhead's ticks at the block's
  // timeline sample while playing (GetCurrentTickPosition isn't delay-compensated), at the edit
  // selection's start while stopped; beats are fractional quarter notes from the ticks, a bar
  // is the time signature's beats of its beat unit, and the loop bounds are ticks too.
  _transport.flags = 0;
  if (aax_transport)
  {
    bool playing = false;
    if (aax_transport->GetCurrentTempo(&_transport.tempo) == AAX_SUCCESS)
      _transport.flags |= CLAP_TRANSPORT_HAS_TEMPO;
    if (aax_transport->IsTransportPlaying(&playing) == AAX_SUCCESS && playing)
      _transport.flags |= CLAP_TRANSPORT_IS_PLAYING;

    int32_t numerator = 4, denominator = 4;
    if (aax_transport->GetCurrentMeter(&numerator, &denominator) == AAX_SUCCESS && numerator > 0 &&
        denominator > 0)
      _transport.flags |= CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
    else
      numerator = denominator = 4;
    _transport.tsig_num = (uint16_t)numerator;
    _transport.tsig_denom = (uint16_t)denominator;

    int64_t sample = 0;
    bool haveSample = aax_transport->GetCurrentNativeSampleLocation(&sample) == AAX_SUCCESS;
    int64_t selection = 0;
    if (!playing && aax_transport->GetTimelineSelectionStartPosition(&selection) == AAX_SUCCESS)
    {
      sample = selection;
      haveSample = true;
    }
    _transport.song_pos_seconds = 0;
    if (haveSample && _samplerate > 0)
    {
      _transport.song_pos_seconds = doubleToSecTime((double)sample / _samplerate);
      _transport.flags |= CLAP_TRANSPORT_HAS_SECONDS_TIMELINE;
    }

    _transport.song_pos_beats = 0;
    _transport.bar_start = 0;
    _transport.bar_number = 0;
    _transport.loop_start_beats = _transport.loop_end_beats = 0;
    _transport.loop_start_seconds = _transport.loop_end_seconds = 0;
    uint32_t ticksPerQuarter = 0;
    int64_t ticks = 0;
    if (aax_transport->GetTicksPerQuarter(&ticksPerQuarter) == AAX_SUCCESS && ticksPerQuarter > 0 &&
        ((haveSample && aax_transport->GetCustomTickPosition(&ticks, sample) == AAX_SUCCESS) ||
         aax_transport->GetCurrentTickPosition(&ticks) == AAX_SUCCESS))
    {
      const double perQuarter = (double)ticksPerQuarter;
      _transport.song_pos_beats = doubleToBeatTime((double)ticks / perQuarter);
      _transport.flags |= CLAP_TRANSPORT_HAS_BEATS_TIMELINE;
      int32_t bars = 0, beats = 0;
      int64_t displayTicks = 0;
      if (haveSample && aax_transport->GetBarBeatPosition(&bars, &beats, &displayTicks, sample) == AAX_SUCCESS &&
          bars >= 1)
      {
        const double quartersPerBar = (double)numerator * 4.0 / (double)denominator;
        _transport.bar_start = doubleToBeatTime((double)(bars - 1) * quartersPerBar);
        _transport.bar_number = bars - 1;
      }
      bool looping = false;
      int64_t loopStart = 0, loopEnd = 0;
      if (aax_transport->GetCurrentLoopPosition(&looping, &loopStart, &loopEnd) == AAX_SUCCESS && looping)
      {
        _transport.loop_start_beats = doubleToBeatTime((double)loopStart / perQuarter);
        _transport.loop_end_beats = doubleToBeatTime((double)loopEnd / perQuarter);
        _transport.flags |= CLAP_TRANSPORT_IS_LOOP_ACTIVE;
      }
    }
  }

  // From the TransportStateChanged notification; the transport node has no
  // recording state.
  if (_recording)
    _transport.flags |= CLAP_TRANSPORT_IS_RECORDING;
  else
    _transport.flags &= ~CLAP_TRANSPORT_IS_RECORDING;

  {
    clap_multi_event_t n;  // re-using the event, initializing everything we don't need twice
    n.header = {sizeof(clap_multi_event_t), 0, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE, 0};
    // AAX can not distinct between all of this, so set all to wildcard
    n.param.note_id = -1;
    n.param.port_index = -1;
    n.param.channel = -1;
    n.param.key = -1;

    // check inserted automation events, we do this before the MIDI notes, so param changes are already applied
    // to NOTE_ONs
    // [Freqlab Nova] only those the packet on mCurrentStateNum has released (\see
    // ClapAsAAX::GenerateCoefficients); one no packet releases goes after kNovaPacketWaitLimit
    // frames, for a host that never delivers the packet
    static constexpr uint32_t kNovaPacketWaitLimit = 16384;
    const uint64_t released =
        context->mCurrentStateNum ? (uint64_t)*context->mCurrentStateNum : UINT64_MAX;
    bool held = false;
    ParamChange c;
    while (_inqueue->peek(c))
    {
      if (c.seq > released && _novaHeldFrames < kNovaPacketWaitLimit)
      {
        held = true;
        break;
      }
      _inqueue->pop(c);
      n.param.param_id = c.paramID;
      n.param.value = c.value;
      n.param.cookie = c.cookie;

      _eventindices.push_back(_events.size());
      _events.emplace_back(n);
    }
    _novaHeldFrames = held ? _novaHeldFrames + (uint32_t)*(context->mNumSamples) : 0;
  }

  // check MIDI IN, the same way: only a described node is a node
  if (_midiInputNode && context->mInputNode)
  {
    auto midiInputStream = context->mInputNode->GetNodeBuffer();
    const AAX_CMidiPacket *midiInPacketPtr = midiInputStream->mBuffer;
    auto numevents = midiInputStream->mBufferSize;
    const uint32_t lastFrame = (uint32_t)std::max<int32_t>(*(context->mNumSamples) - 1, 0);  // [Freqlab Nova]
    _novaSysExComplete.clear();  // [Freqlab Nova] last block's messages were delivered

    clap_multi_event_t n;  // re-using the event
    n.note.header.space_id = CLAP_CORE_EVENT_SPACE_ID;

    while ((0 < numevents) && (NULL != midiInPacketPtr))
    {
      // this is the same for all packets
      n.note.header.flags = (midiInPacketPtr->mIsImmediate) ? CLAP_EVENT_IS_LIVE : 0;
      // [Freqlab Nova] clamped into the block, as a CLAP event must be
      n.note.header.time = std::min<uint32_t>(midiInPacketPtr->mTimestamp, lastFrame);
      n.note.header.size = sizeof(clap_event_note);

      // [Freqlab Nova] SysEx arrives as runs of packets of up to four bytes \see novaFeedSysEx()
      if (novaFeedSysEx(n.note.header.time, midiInPacketPtr))
      {
        ++midiInPacketPtr;
        --numevents;
        continue;
      }

      if (AAX::IsNoteOff(midiInPacketPtr) && !_midi_prefer_mididialect)
      {
        n.note.header.type = CLAP_EVENT_NOTE_OFF;
        n.note.channel = midiInPacketPtr->mData[0] & 0x0F;  // channel
        n.note.note_id = -1;
        n.note.port_index = _midi_first_portid;
        n.note.velocity = midiInPacketPtr->mData[2];
        n.note.key = midiInPacketPtr->mData[1];
        _eventindices.push_back(_events.size());
        _events.emplace_back(n);
      }
      else if (AAX::IsNoteOn(midiInPacketPtr) && !_midi_prefer_mididialect)
      {
        n.note.header.type = CLAP_EVENT_NOTE_ON;
        n.note.channel = midiInPacketPtr->mData[0] & 0x0F;  // channel
        n.note.note_id = -1;
        n.note.port_index = _midi_first_portid;
        n.note.velocity = midiInPacketPtr->mData[2];
        n.note.key = midiInPacketPtr->mData[1];
        _eventindices.push_back(_events.size());
        _events.emplace_back(n);
      }
      else if ((midiInPacketPtr->mData[0] & 0XF0) < 0xF0)
      {
        n.midi.header.type = CLAP_EVENT_MIDI;
        n.note.note_id = -1;
        n.note.port_index = _midi_first_portid;
        n.midi.data[0] = midiInPacketPtr->mData[0];
        n.midi.data[1] = midiInPacketPtr->mData[1];
        n.midi.data[2] = midiInPacketPtr->mData[2];
        // ignoring midiInPacketPtr->mData[4];

        _eventindices.push_back(_events.size());
        _events.emplace_back(n);
      }

      ++midiInPacketPtr;
      --numevents;
    }
    // [Freqlab Nova] the SysEx messages the packets completed
    for (const auto &message : _novaSysExMessages)
    {
      clap_multi_event_t sysex;
      sysex.sysex.header = {sizeof(clap_event_midi_sysex_t), message.time, CLAP_CORE_EVENT_SPACE_ID,
                            CLAP_EVENT_MIDI_SYSEX, 0};
      sysex.sysex.port_index = _midi_first_portid;
      sysex.sysex.buffer = _novaSysExComplete.data() + message.start;
      sysex.sysex.size = message.size;
      _eventindices.push_back(_events.size());
      _events.emplace_back(sysex);
    }
    _novaSysExMessages.clear();
  }

  _proc.frames_count = *(context->mNumSamples);
  const int bypassState = (context->mBypass && *context->mBypass != 0) ? 1 : 0;

  if (_bypassParameter && bypassState != _lastBypassState)
  {
    // AAX owns master bypass as a host data port. Forward state changes as
    // CLAP parameter events so the plugin's bypass state remains authoritative.
    clap_multi_event_t n;
    n.header = {sizeof(clap_event_param_value_t), 0, CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE,
                0};
    n.param.param_id = _bypassParameter->_clap_param_info.id;
    n.param.cookie = _bypassParameter->_clap_param_info.cookie;
    n.param.note_id = -1;
    n.param.port_index = -1;
    n.param.channel = -1;
    n.param.key = -1;
    n.param.value = bypassState ? _bypassParameter->_clap_param_info.max_value
                                : _bypassParameter->_clap_param_info.min_value;

    _eventindices.push_back(_events.size());
    _events.emplace_back(n);
  }
  _lastBypassState = bypassState;

  // Point the CLAP ports at the AAX stems. Each port used to take the next
  // channels of the AAX arrays, so any port past the main one read and wrote
  // beyond the channels AAX provides.
  routeAudio(context);

  if (bypassState && !_bypassParameter)
  {
    // Without a CLAP bypass parameter there is no plugin state to drive. Match
    // host bypass semantics by bypassing the processor: the main input passes
    // through to the main output, and every other output is silent.
    for (uint32_t i = 0; i < _proc.audio_outputs_count; ++i)
    {
      for (uint32_t c = 0; c < _output_ports[i].channel_count; ++c)
      {
        float *output = _output_ports[i].data32[c];
        if (!output) continue;

        const float *input = nullptr;
        if ((int32_t)i == _mainOutputPort && _mainInputPort >= 0 &&
            c < _input_ports[_mainInputPort].channel_count)
        {
          input = _input_ports[_mainInputPort].data32[c];
        }

        if (input)
          std::memmove(output, input, sizeof(float) * _proc.frames_count);
        else
          std::memset(output, 0, sizeof(float) * _proc.frames_count);
      }
    }
    // The plugin is skipped, but the cycle still has to end the same way as a
    // processed one: placeholder stems need their passthrough and the output
    // node must not outlive this call.
    finishProcessCycle(context);
    return;
  }

  // sort all indices
  sortEventIndices();

  auto status = _plugin->process(_plugin, &_proc);
  switch (status)
  {
    case CLAP_PROCESS_ERROR:
      // erase the output buffers on error - signal error how?
      for (uint32_t i = 0; i < _proc.audio_outputs_count; ++i)
      {
        for (uint32_t c = 0; c < _output_ports[i].channel_count; ++c)
        {
          memset(_output_ports[i].data32[c], 0, sizeof(float) * (_proc.frames_count));
        }
      }
      break;

      // Processing succeeded, keep processing.
    case CLAP_PROCESS_CONTINUE:
      // Processing succeeded, keep processing if the output is not quiet.
    case CLAP_PROCESS_CONTINUE_IF_NOT_QUIET:
      // Rely upon the plugin's tail to determine if the plugin should continue to process.
      // see clap_plugin_tail
    case CLAP_PROCESS_TAIL:
      // Processing succeeded, but no more processing is required,
      // until the next event or variation in audio input.
    case CLAP_PROCESS_SLEEP:
      break;
  }

  finishProcessCycle(context);
}

void AAXProcessAdapter::finishProcessCycle(SAAX_Wrapper_AlgorithmicContext *context)
{
  silenceUnwrittenOutputs(context);
  postMeters(context, false);

  // Placeholder-stem passthrough: for a pure-MIDI CLAP the component still
  // carries an AAX audio bus but the CLAP has no audio ports, so it never wrote
  // the output. Copy the AAX input straight to the output (silence if there is
  // no matching input channel) so the MIDI-effect insert is audio-transparent,
  // matching the AAX SDK's DemoMIDI_Transpose.
  if (_placeholderOutChannels > 0)
  {
    const int32_t numSamples = *(context->mNumSamples);
    for (uint32_t ch = 0; ch < _placeholderOutChannels; ++ch)
    {
      float *out = context->mAudioOutputs ? context->mAudioOutputs[ch] : nullptr;
      if (!out) continue;
      if (ch < _placeholderInChannels && context->mAudioInputs && context->mAudioInputs[ch])
        memcpy(out, context->mAudioInputs[ch], sizeof(float) * (size_t)numSamples);
      else
        memset(out, 0, sizeof(float) * (size_t)numSamples);
    }
  }

  // Outgoing MIDI was already posted to _outputNode from enqueueOutputEvent()
  // during _plugin->process(). Drop the node so it can never be used stale.
  _outputNode = nullptr;
}

void AAXProcessAdapter::routeAudio(SAAX_Wrapper_AlgorithmicContext *context)
{
  if (_mainInputPort >= 0)
  {
    auto &pointers = _inputPointers[_mainInputPort];
    for (uint32_t c = 0; c < pointers.size(); ++c)
    {
      const uint32_t a = c < _layout.channelMapIn.size() ? _layout.channelMapIn[c] : c;
      float *buffer = nullptr;
      if (a < _layout.aaxInChannels && context->mAudioInputs) buffer = context->mAudioInputs[a];
      pointers[c] = buffer ? buffer : _silence.data();
    }
  }

  if (_sidechainPort >= 0)
  {
    // AAX side-chains are mono: every channel of the CLAP port gets it. An index
    // of 0 means nothing is connected.
    float *sidechain = _silence.data();
    if (context->mSideChainP && context->mAudioInputs)
    {
      const int32_t index = *(context->mSideChainP);
      if (index > 0 && context->mAudioInputs[index]) sidechain = context->mAudioInputs[index];
    }
    for (auto &pointer : _inputPointers[_sidechainPort]) pointer = sidechain;
  }

  if (_mainOutputPort >= 0)
  {
    auto &pointers = _outputPointers[_mainOutputPort];
    for (uint32_t c = 0; c < pointers.size(); ++c)
    {
      const uint32_t a = c < _layout.channelMapOut.size() ? _layout.channelMapOut[c] : c;
      float *buffer = nullptr;
      if (a < _layout.aaxOutChannels && context->mAudioOutputs) buffer = context->mAudioOutputs[a];
      pointers[c] = buffer ? buffer : _outputScratch[_mainOutputPort][c].data();
    }
  }

  for (const auto &route : _auxRoutes)
  {
    if (route.port < 0) continue;
    auto &pointers = _outputPointers[route.port];
    for (uint32_t c = 0; c < pointers.size(); ++c)
    {
      float *buffer = nullptr;
      if (c < route.channels && context->mAudioOutputs)
        buffer = context->mAudioOutputs[route.firstChannel + c];
      pointers[c] = buffer ? buffer : _outputScratch[route.port][c].data();
    }
  }
}

float AAXProcessAdapter::meterValue(const AAXProcessLayout::Meter &meter, double value)
{
  // [Freqlab Nova] max may be below min: see AAXProcessLayout::Meter::reduction
  const double range = meter.max - meter.min;
  return range != 0.0 ? (float)std::clamp((value - meter.min) / range, 0.0, 1.0) : 0.0f;
}

bool AAXProcessAdapter::updateMeter(const clap_event_param_value_t *event)
{
  for (size_t k = 0; k < _layout.meters.size(); ++k)
  {
    if (_layout.meters[k].id != event->param_id) continue;
    _meterValues[k].store(meterValue(_layout.meters[k], event->value));
    return true;
  }
  return false;
}

void AAXProcessAdapter::postMeters(SAAX_Wrapper_AlgorithmicContext *context, bool silence)
{
  // mMeters is a meter field only when meters were described (AddMeters);
  // otherwise it points at placeholder private data and must not be written.
  if (_meterValues.empty() || !context->mMeters) return;
  float *const taps = *(context->mMeters);
  if (!taps) return;
  // One value per tap per render (AAX_CMeterPort); the host keeps the peaks. A
  // parameter only sends a value when it changes, so the last one is held.
  for (size_t k = 0; k < _meterValues.size(); ++k) taps[k] = silence ? 0.0f : _meterValues[k].load();
}

void AAXProcessAdapter::silenceUnwrittenOutputs(SAAX_Wrapper_AlgorithmicContext *context)
{
  if (!context->mAudioOutputs) return;
  const size_t bytes = sizeof(float) * (size_t)*(context->mNumSamples);
  for (auto a : _unwrittenOutputs)
  {
    if (context->mAudioOutputs[a]) memset(context->mAudioOutputs[a], 0, bytes);
  }
}

void AAXProcessAdapter::flush()
{
  this->_ext_param->flush(_plugin, &_in_events, &_out_events);
}

void AAXProcessAdapter::sortEventIndices()
{
  // just sorting the index
  // an item must be sorted to front of
  // if the timestamp if event[a] is earlier than
  // the timestamp of event[b].
  // if they have the same timestamp, the index must be preserved

  std::sort(_eventindices.begin(), _eventindices.end(),
            [&](size_t const &a, size_t const &b)
            {
              auto t1 = _events[a].header.time;
              auto t2 = _events[b].header.time;
              return (t1 == t2) ? (a < b) : (t1 < t2);
            });
}

bool AAXProcessAdapter::output_events_try_push(const clap_output_events *list,
                                               const clap_event_header_t *event)
{
  auto self = static_cast<AAXProcessAdapter *>(list->ctx);
  // mainly used for CLAP_EVENT_NOTE_CHOKE and CLAP_EVENT_NOTE_END
  // but also for parameter changes
  return self->enqueueOutputEvent(event);
}

bool AAXProcessAdapter::enqueueOutputEvent(const clap_event_header_t *event)
{
  switch (event->type)
  {
    case CLAP_EVENT_NOTE_ON:
    {
      auto nevt = reinterpret_cast<const clap_event_note *>(event);
      uint8_t bytes[3] = {(uint8_t)(0x90 | (nevt->channel & 0x0F)), (uint8_t)(nevt->key & 0x7F),
                          (uint8_t)(std::lround(nevt->velocity * 127.0) & 0x7F)};
      postMIDI1(nevt->header.time, bytes, 3);
    }
      return true;
    case CLAP_EVENT_NOTE_OFF:
    {
      auto nevt = reinterpret_cast<const clap_event_note *>(event);
      uint8_t bytes[3] = {(uint8_t)(0x80 | (nevt->channel & 0x0F)), (uint8_t)(nevt->key & 0x7F),
                          (uint8_t)(std::lround(nevt->velocity * 127.0) & 0x7F)};
      postMIDI1(nevt->header.time, bytes, 3);
    }
      return true;
    case CLAP_EVENT_NOTE_END:
    case CLAP_EVENT_NOTE_CHOKE:
      removeFromActiveNotes((const clap_event_note *)(event));
      return true;
      break;
    case CLAP_EVENT_NOTE_EXPRESSION:
      return true;
      break;
    case CLAP_EVENT_PARAM_VALUE:
    {
      auto ev = (clap_event_param_value *)event;
      // A meter parameter's value goes to its meter tap; it is not an AAX parameter.
      if (updateMeter(ev)) return true;
      _automation->onPerformEdit(ev);
    }

      return true;
      break;
    case CLAP_EVENT_PARAM_MOD:
      return true;
      break;
    case CLAP_EVENT_PARAM_GESTURE_BEGIN:
    {
      auto ev = (clap_event_param_gesture *)event;
      _automation->onBeginEdit(ev->param_id);
    }
      return true;

      break;
    case CLAP_EVENT_PARAM_GESTURE_END:
    {
      auto ev = (clap_event_param_gesture *)event;
      _automation->onEndEdit(ev->param_id);
    }
      return true;
      break;

    case CLAP_EVENT_MIDI:
    {
      auto mevt = reinterpret_cast<const clap_event_midi *>(event);
      postMIDI1(mevt->header.time, mevt->data, midi1CVLength(mevt->data[0]));
    }
      return true;
      break;
    case CLAP_EVENT_MIDI_SYSEX:
    {
      auto sevt = reinterpret_cast<const clap_event_midi_sysex *>(event);
      postSysEx(sevt->header.time, sevt->buffer, sevt->size);
    }
      return true;
      break;
    case CLAP_EVENT_MIDI2:
    {
      // AAX is a MIDI 1.0 wire, so down-convert. Only channel-voice UMP
      // messages have a MIDI 1.0 equivalent: MT 0x4 (MIDI 2.0 CV) via the
      // shared kernel, MT 0x2 (a MIDI 1.0 CV already wrapped in a UMP) by
      // unpacking the three bytes. SysEx7 (MT 0x3) and utility messages are
      // dropped (Pro Tools would not route them anyway).
      auto m2evt = reinterpret_cast<const clap_event_midi2 *>(event);
      const uint32_t messageType = (m2evt->data[0] >> 28) & 0xFu;
      if (messageType == 0x4u)
      {
        uint8_t out[3];
        int n = ClapWrapper::detail::shared::midi2ChannelVoiceToMidi1(m2evt->data, out);
        if (n > 0) postMIDI1(m2evt->header.time, out, (uint32_t)n);
      }
      else if (messageType == 0x2u)
      {
        const uint8_t status = (uint8_t)((m2evt->data[0] >> 16) & 0xFFu);
        uint8_t out[3] = {status, (uint8_t)((m2evt->data[0] >> 8) & 0xFFu),
                          (uint8_t)(m2evt->data[0] & 0xFFu)};
        postMIDI1(m2evt->header.time, out, midi1CVLength(status));
      }
    }
      return true;
      break;
    default:
      break;
  }
  return false;
}

void AAXProcessAdapter::addToActiveNotes(const clap_event_note *note)
{
  for (auto &i : _activeNotes)
  {
    if (!i.used)
    {
      i.note_id = note->note_id;
      i.port_index = note->port_index;
      i.channel = note->channel;
      i.key = note->key;
      i.used = true;
      return;
    }
  }
  _activeNotes.emplace_back(ActiveNote{true, note->note_id, note->port_index, note->channel, note->key});
}

void AAXProcessAdapter::removeFromActiveNotes(const clap_event_note *note)
{
  for (auto &i : _activeNotes)
  {
    if (i.used && i.port_index == note->port_index && i.channel == note->channel &&
        i.note_id == note->note_id)
    {
      i.used = false;
    }
  }
}

void AAXProcessAdapter::postMIDI1(uint32_t timestamp, const uint8_t *bytes, uint32_t length)
{
  // No output node when the plugin declares no MIDI out (the descriptor
  // installs a private-data placeholder instead) or outside a process() call.
  if (!_outputNode || length == 0) return;
  if (length > 4) length = 4;  // AAX_CMidiPacket carries at most 4 bytes

  // Drop anything Pro Tools won't route out of a plug-in.
  if (!proToolsAcceptsMidi1(bytes[0], length > 1 ? bytes[1] : 0)) return;

  AAX_CMidiPacket packet;
  packet.mTimestamp = timestamp;
  packet.mLength = length;
  packet.mIsImmediate = false;
  for (uint32_t i = 0; i < 4; ++i) packet.mData[i] = (i < length) ? bytes[i] : 0;

  _outputNode->PostMIDIPacket(&packet);
}

void AAXProcessAdapter::postSysEx(uint32_t timestamp, const uint8_t *data, uint32_t size)
{
  // AAX carries SysEx as a series of AAX_CMidiPackets of up to 4 bytes each,
  // sharing one timestamp; the host reassembles them. The 0xF0/0xF7 framing is
  // kept intact. Note: Pro Tools does not list SysEx among the MIDI messages it
  // routes out of a plug-in, so this is best-effort for hosts that do.
  if (!_outputNode || !data || size == 0) return;

  for (uint32_t offset = 0; offset < size; offset += 4)
  {
    const uint32_t chunk = std::min<uint32_t>(4, size - offset);
    AAX_CMidiPacket packet;
    packet.mTimestamp = timestamp;
    packet.mLength = chunk;
    packet.mIsImmediate = false;
    for (uint32_t i = 0; i < 4; ++i) packet.mData[i] = (i < chunk) ? data[offset + i] : 0;
    _outputNode->PostMIDIPacket(&packet);
  }
}

uint32_t AAXProcessAdapter::input_events_size(const struct clap_input_events *list)
{
  auto self = static_cast<AAXProcessAdapter *>(list->ctx);
  return (uint32_t)self->_events.size();
}

const clap_event_header_t *AAXProcessAdapter::input_events_get(const struct clap_input_events *list,
                                                               uint32_t index)
{
  auto self = static_cast<AAXProcessAdapter *>(list->ctx);
  if (self->_events.size() > index)
  {
    // we can safely return the note.header also for other event types
    // since they are at the same memory address
    auto realindex = self->_eventindices[index];
    return &(self->_events[realindex].header);
  }
  return nullptr;
}

// [Freqlab Nova] SysEx from the MIDI node, as Nova's own AAX backend takes it: runs of packets of
// up to four bytes, the first starting with F0 and the last holding F7. A message may span
// blocks; one that ends is delivered with the block it ends in. Returns true when the packet
// was SysEx. The buffers are sized once, so nothing allocates on the audio thread.
bool AAXProcessAdapter::novaFeedSysEx(uint32_t time, const AAX_CMidiPacket *packet)
{
  const uint32_t length = std::min<uint32_t>(packet->mLength, 4);
  if (length == 0) return false;
  const uint8_t first = packet->mData[0];
  if (first == 0xF0)
  {
    _novaSysExPartial.clear();
    _novaSysExOverflowed = false;
    _novaSysExActive = true;
  }
  else if (!_novaSysExActive || (first >= 0x80 && first != 0xF7))
  {
    // a status byte ends any message without its F7
    if (_novaSysExActive && first < 0xF8) _novaSysExActive = false;
    return false;
  }
  for (uint32_t i = 0; i < length; ++i)
  {
    const uint8_t byte = packet->mData[i];
    if (_novaSysExPartial.size() < _novaSysExPartial.capacity())
      _novaSysExPartial.push_back(byte);
    else
      _novaSysExOverflowed = true;
    if (byte != 0xF7) continue;
    _novaSysExActive = false;
    const size_t start = _novaSysExComplete.size();
    if (!_novaSysExOverflowed && start + _novaSysExPartial.size() <= _novaSysExComplete.capacity() &&
        _novaSysExMessages.size() < _novaSysExMessages.capacity())
    {
      _novaSysExComplete.insert(_novaSysExComplete.end(), _novaSysExPartial.begin(),
                                _novaSysExPartial.end());
      _novaSysExMessages.push_back({time, (uint32_t)start, (uint32_t)_novaSysExPartial.size()});
    }
    break;
  }
  return true;
}
