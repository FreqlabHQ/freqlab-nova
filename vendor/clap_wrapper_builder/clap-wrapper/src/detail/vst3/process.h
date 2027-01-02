#pragma once

/*
    VST3 process adapter

    Copyright (c) 2022 Timo Kaluza (defiantnerd)
    
    This file is part of the clap-wrappers project which is released under MIT License.
    See file LICENSE or go to https://github.com/free-audio/clap-wrapper for full license details.
    
    
    The process adapter is responible to translate events, timing information 

*/

#include <clap/clap.h>
#include "clapwrapper/nova.h"  // [Freqlab Nova]

#ifdef __GNUC__
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wextra"
#endif

#include <pluginterfaces/vst/ivstevents.h>
#include <pluginterfaces/vst/ivstaudioprocessor.h>
#include <public.sdk/source/vst/vstparameters.h>
#include <public.sdk/source/vst/vstbus.h>

#ifdef __GNUC__
#pragma GCC diagnostic pop
#endif

#include <vector>
#include <array>
#include <memory>

#include "../clap/automation.h"
#include "../shared/midi_translation.h"

namespace Clap
{
class ProcessAdapter
{
 public:
  typedef union clap_multi_event
  {
    clap_event_header_t header;
    clap_event_note_t note;
    clap_event_midi_t midi;
    clap_event_midi_sysex_t sysex;
    clap_event_param_value_t param;
    clap_event_note_expression_t noteexpression;
  } clap_multi_event_t;

#if 0
		// the bitly helpers. These names conflict with macOS params.h but are
      // unused, so for now comment out
		static void setbit(uint64_t& val, int bit, bool value)
		{
			if (value) val |= ((uint64_t)1 << bit); else val &= ~((uint64_t)1 << bit);
		}
		static void setbits(uint64_t& val, int pos, int nbits, bool value)
		{
			uint64_t mask = (((uint64_t)1 << nbits) - 1);
			val &= ~(mask << pos);
			if (value) val |= mask << pos;
		}
#endif
  // Indexed by CLAP output port; -1 means that VST3 omitted the port because its
  // dialect cannot be represented by a VST3 event bus.
  void setupProcessing(const clap_plugin_t *plugin, const clap_plugin_params_t *ext_params,
                       Steinberg::Vst::BusList &audioinputs, Steinberg::Vst::BusList &audiooutputs,
                       uint32_t numSamples, Steinberg::int32 symbolicSampleSize,
                       size_t numEventInputs,
                       const std::vector<int32_t> &outputEventBusByPort,
                       Steinberg::Vst::ParameterContainer &params,
                       Steinberg::Vst::IComponentHandler *componenthandler, IAutomation *automation,
                       std::vector<clap_id> &gesturedParameters, bool enablePolyPressure,
                       bool supportsTuningNoteExpression);
  void process(Steinberg::Vst::ProcessData &data);
  void flush();
  // [Freqlab Nova] what the host's process context and chord and scale events say that CLAP's
  // transport has no field for, passed before each process call (NOVA_PLUGIN_TRANSPORT_CONTEXT)
  void setNovaTransportContext(const nova_plugin_transport_context_t *ext)
  {
    _novaTransportContextExt = ext;
  }
  void processOutputParams(Steinberg::Vst::ProcessData &data);
  // Zeroes the host's output buffers of the block being processed.
  void silenceHostOutputs();
  void activateAudioBus(Steinberg::Vst::BusDirection dir, Steinberg::int32 index,
                        Steinberg::TBool state);

  // C callbacks
  static uint32_t input_events_size(const struct clap_input_events *list);
  static const clap_event_header_t *input_events_get(const struct clap_input_events *list,
                                                     uint32_t index);

  static bool output_events_try_push(const struct clap_output_events *list,
                                     const clap_event_header_t *event);

 private:
  void sortEventIndices();
  void processInputEvents(Steinberg::Vst::IEventList *eventlist);

  bool enqueueOutputEvent(const clap_event_header_t *event);
  // a CLAP note expression as a VST3 note expression value (pressure as a poly
  // pressure event), addressed to a note the plugin sent
  bool enqueueNoteExpressionOutputEvent(const clap_event_note_expression_t &event);
  // the VST3 note id of a note the plugin sent and has not ended, -1 when none
  int32_t outputNoteId(int16_t port, int16_t channel, int16_t key) const;
  int32_t outputBusIndex(int32_t portIndex) const;
  void addToActiveNotes(const clap_event_note *note);
  void removeFromActiveNotes(const clap_event_note *note);

  // the plugin
  const clap_plugin_t *_plugin = nullptr;
  const clap_plugin_params_t *_ext_params = nullptr;

  Steinberg::Vst::ParameterContainer *parameters = nullptr;
  Steinberg::Vst::IComponentHandler *_componentHandler = nullptr;
  IAutomation *_automation = nullptr;
  Steinberg::Vst::BusList *_audioinputs = nullptr;
  Steinberg::Vst::BusList *_audiooutputs = nullptr;
  std::vector<int32_t> _outputEventBusByPort;

  // for automation gestures
  std::vector<clap_id> *_gesturedParameters = nullptr;

  // for INoteExpression
  struct ActiveNote
  {
    bool used = false;
    int32_t note_id;  // -1 if unspecified, otherwise >=0
    int16_t port_index;
    int16_t channel;  // 0..15
    int16_t key;      // 0..127
  };
  std::vector<ActiveNote> _activeNotes;

  std::unique_ptr<clap_audio_buffer_t[]> _input_ports;
  std::unique_ptr<clap_audio_buffer_t[]> _output_ports;
  clap_event_transport_t _transport = {};
  clap_input_events_t _in_events = {};
  clap_output_events_t _out_events = {};

  // [Freqlab Nova] The channel pointers each port hands the plugin, and scratch for the
  // channels a host passes as null: a bus the host switched off arrives with its channel
  // count and null channels, which CLAP doesn't allow. Scratch is in the sample size of
  // setupProcessing(), one channel of the largest block each. \see bindChannels()
  struct PortChannels
  {
    std::vector<float *> pointers32;
    std::vector<double *> pointers64;
    std::vector<std::vector<float>> scratch32;
    std::vector<std::vector<double>> scratch64;
  };
  std::vector<PortChannels> _inputChannels;
  std::vector<PortChannels> _outputChannels;
  static std::vector<PortChannels> makePortChannels(const clap_audio_buffer_t *ports, uint32_t count,
                                                    uint32_t numSamples,
                                                    Steinberg::int32 symbolicSampleSize);
  // [Freqlab Nova] Copies each input channel that shares memory with an output channel other
  // than its in-place partner (same port, same channel, same address) into its scratch, and
  // points it there. A host that renders in one buffer does this when it skips a bus it
  // switched off: the channels of the busses after it land on other busses' memory. VST3
  // allows it; CLAP pairs an input with its in-place partner only. [audio-thread]
  template <typename T>
  void copyAliasedInputs(std::vector<T *> PortChannels::*pointers,
                         std::vector<std::vector<T>> PortChannels::*scratch, uint32_t frames);

  clap_process_t _processData = {-1, 0, &_transport, nullptr, nullptr, 0, 0, &_in_events, &_out_events};

  Steinberg::Vst::ProcessData *_vstdata = nullptr;

  std::vector<clap_multi_event_t> _events;
  std::vector<size_t> _eventindices;

  // owns output SysEx payloads: the host reads them after process() returns
  ClapWrapper::detail::shared::SysExBufferPool _sysexOutBuffers;

  // Notes the plugin sent and has not ended, so that its note expressions can be
  // addressed to them: VST3 names the note of a note expression by id only. A note
  // sent without an id gets one of the wrapper's. Fixed size, so the audio thread
  // never allocates; past it a note goes out without an id.
  struct OutputNote
  {
    bool used = false;
    int16_t port_index = 0;
    int16_t channel = 0;
    int16_t key = 0;
    int32_t note_id = -1;
  };
  static constexpr size_t outputNoteCapacity = 256;
  std::array<OutputNote, outputNoteCapacity> _outputNotes{};
  // ids for notes sent without one, well away from the small ids a plugin chooses
  int32_t _nextOutputNoteId = 0x40000000;

  bool _supportsPolyPressure = false;
  bool _supportsTuningNoteExpression = false;

  // [Freqlab Nova] \see setNovaTransportContext()
  void novaTransportFromContext();
  void novaTransportFromEvent(const Steinberg::Vst::Event &event);
  const nova_plugin_transport_context_t *_novaTransportContextExt = nullptr;
  nova_transport_context_t _novaTransportContext{};
};

}  // namespace Clap
