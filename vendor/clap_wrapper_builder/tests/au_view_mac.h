// [Freqlab Nova] au_view_mac.mm, for au_wrapper.cpp.
#pragma once

#include <AudioToolbox/AudioToolbox.h>

struct NovaViewSize
{
  double width = 0;
  double height = 0;
};

// Opens the AU's Cocoa view offscreen, records its size in `initial`, then sets its frame to
// each of `requests` in turn and records the size it took in `results`, and the size it
// keeps when set to that result again in `again`. False, with a message in `error`, when
// the view can't be made.
bool nova_test_au_view_resize(AudioUnit unit, const AudioUnitCocoaViewInfo *info,
                              const NovaViewSize *requests, NovaViewSize *results, NovaViewSize *again,
                              int count, NovaViewSize *initial, char *error, unsigned long errorSize);

// Opens the AU's Cocoa view offscreen with the unit initialized, then uninitializes and
// initializes the unit again (as Live and REAPER do to change the sample rate), and detaches
// the view from its window and attaches it again. `before` and `after` count the subviews
// the editor put in the view at the start and at the end. False, with a message in `error`,
// when the view can't be made.
bool nova_test_au_view_reinitialize(AudioUnit unit, const AudioUnitCocoaViewInfo *info,
                                    unsigned long *before, unsigned long *after, char *error,
                                    unsigned long errorSize);
