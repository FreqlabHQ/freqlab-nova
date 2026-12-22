// [Freqlab Nova] The AU regression host's editor view: the Cocoa view class the AU names
// (kAudioUnitProperty_CocoaUI), created and embedded in an offscreen window (far off any
// screen, never ordered front), then resized the way a host resizes it.
#import <AppKit/AppKit.h>
#import <AudioToolbox/AudioToolbox.h>
#import <AudioUnit/AUCocoaUIView.h>

#include "au_view_mac.h"

#include <cstdio>

namespace
{
void pump(double seconds)
{
  CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, false);
}

NSSize frameSize(NSView *view)
{
  return view.frame.size;
}
}  // namespace

namespace
{
NSView *makeView(AudioUnit unit, const AudioUnitCocoaViewInfo *info, char *error,
                 unsigned long errorSize)
{
  NSBundle *bundle = [NSBundle bundleWithURL:(__bridge NSURL *)info->mCocoaAUViewBundleLocation];
  Class factoryClass = [bundle classNamed:(__bridge NSString *)info->mCocoaAUViewClass[0]];
  if (!factoryClass || ![factoryClass conformsToProtocol:@protocol(AUCocoaUIBase)])
  {
    std::snprintf(error, errorSize, "the CocoaUI class is missing or not an AUCocoaUIBase");
    return nil;
  }
  id<AUCocoaUIBase> factory = [[factoryClass alloc] init];
  NSView *view = [factory uiViewForAudioUnit:unit withSize:NSMakeSize(400, 300)];
  if (!view) std::snprintf(error, errorSize, "uiViewForAudioUnit returned nil");
  return view;
}

NSWindow *offscreenWindow()
{
  NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(-30000, -30000, 1600, 1200)
                                                 styleMask:NSWindowStyleMaskBorderless
                                                   backing:NSBackingStoreBuffered
                                                     defer:NO];
  window.releasedWhenClosed = NO;
  return window;
}
}  // namespace

bool nova_test_au_view_reinitialize(AudioUnit unit, const AudioUnitCocoaViewInfo *info,
                                    unsigned long *before, unsigned long *after, char *error,
                                    unsigned long errorSize)
{
  @autoreleasepool
  {
    [NSApplication sharedApplication];
    NSView *view = makeView(unit, info, error, errorSize);
    if (!view) return false;
    NSWindow *window = offscreenWindow();
    [window.contentView addSubview:view];
    pump(0.3);
    *before = view.subviews.count;
    AudioUnitUninitialize(unit);
    pump(0.1);
    if (AudioUnitInitialize(unit) != noErr)
    {
      std::snprintf(error, errorSize, "AudioUnitInitialize failed after AudioUnitUninitialize");
      return false;
    }
    [view removeFromSuperview];
    pump(0.1);
    [window.contentView addSubview:view];
    pump(0.1);
    *after = view.subviews.count;
    [view removeFromSuperview];
    [window close];
    view = nil;
    pump(0.3);
    return true;
  }
}

bool nova_test_au_view_resize(AudioUnit unit, const AudioUnitCocoaViewInfo *info,
                              const NovaViewSize *requests, NovaViewSize *results, NovaViewSize *again,
                              int count, NovaViewSize *initial, char *error, unsigned long errorSize)
{
  @autoreleasepool
  {
    [NSApplication sharedApplication];
    NSView *view = makeView(unit, info, error, errorSize);
    if (!view) return false;
    NSWindow *window = offscreenWindow();
    [window.contentView addSubview:view];
    pump(0.3);
    const NSSize start = frameSize(view);
    initial->width = start.width;
    initial->height = start.height;
    for (int i = 0; i < count; ++i)
    {
      [view setFrame:NSMakeRect(0, 0, requests[i].width, requests[i].height)];
      pump(0.05);
      const NSSize size = frameSize(view);
      results[i].width = size.width;
      results[i].height = size.height;
      [view setFrame:NSMakeRect(0, 0, size.width, size.height)];
      pump(0.05);
      const NSSize kept = frameSize(view);
      again[i].width = kept.width;
      again[i].height = kept.height;
    }
    [view removeFromSuperview];
    [window close];
    view = nil;
    pump(0.3);
    return true;
  }
}
