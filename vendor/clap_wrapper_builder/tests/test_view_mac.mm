// [Freqlab Nova] An offscreen AppKit window for the VST3 regression host's editor check:
// far off any screen and never ordered front, so nothing appears.
#import <Cocoa/Cocoa.h>

extern "C" void *nova_test_open_window(int width, int height)
{
  [NSApplication sharedApplication];
  NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(-30000, -30000, width, height)
                                                 styleMask:NSWindowStyleMaskBorderless
                                                   backing:NSBackingStoreBuffered
                                                     defer:NO];
  window.releasedWhenClosed = NO;
  return (__bridge_retained void *)window;
}

extern "C" void *nova_test_window_view(void *window)
{
  return (__bridge void *)((__bridge NSWindow *)window).contentView;
}

extern "C" void nova_test_close_window(void *window)
{
  NSWindow *owned = (__bridge_transfer NSWindow *)window;
  [owned close];
}
