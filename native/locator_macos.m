#import <AppKit/AppKit.h>
#include "locator_taps.h"

@interface EryPulseView : NSView
@property CGFloat radius;
@end

@implementation EryPulseView
- (void)drawRect:(NSRect)dirtyRect {
    [[NSColor clearColor] setFill];
    NSRectFillUsingOperation(dirtyRect, NSCompositingOperationCopy);
    CGFloat radius = self.radius;
    NSRect ring = NSInsetRect(self.bounds, NSWidth(self.bounds)/2-radius, NSHeight(self.bounds)/2-radius);
    NSBezierPath *path = [NSBezierPath bezierPathWithOvalInRect:ring];
    [[NSColor colorWithRed:0.20 green:0.88 blue:0.81 alpha:1.0] setStroke];
    path.lineWidth = 4;
    [path stroke];
}
@end

static NSPanel *panel;
static NSTimer *animation;
static id globalMonitor, localMonitor;

static void show_pulse(void) {
    if (!panel) {
        panel = [[NSPanel alloc] initWithContentRect:NSMakeRect(0, 0, 140, 140)
            styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
            backing:NSBackingStoreBuffered defer:NO];
        panel.opaque = NO;
        panel.backgroundColor = NSColor.clearColor;
        panel.hasShadow = NO;
        panel.hidesOnDeactivate = NO;
        panel.ignoresMouseEvents = YES;
        panel.level = NSPopUpMenuWindowLevel;
        panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorFullScreenAuxiliary;
        panel.animationBehavior = NSWindowAnimationBehaviorNone;
        panel.contentView = [[EryPulseView alloc] initWithFrame:NSMakeRect(0, 0, 140, 140)];
    }
    NSPoint point = NSEvent.mouseLocation;
    EryPulseView *view = (EryPulseView *)panel.contentView;
    view.radius = 10;
    view.needsDisplay = YES;
    NSRect frame = panel.frame;
    frame.origin = NSMakePoint(point.x-70, point.y-70);
    [panel setFrame:frame display:NO animate:NO];
    [panel orderFrontRegardless];
    [animation invalidate];
    NSTimeInterval start = NSProcessInfo.processInfo.systemUptime;
    animation = [NSTimer timerWithTimeInterval:0.02 repeats:YES block:^(NSTimer *timer) {
        double progress = (NSProcessInfo.processInfo.systemUptime - start) / 0.64;
        if (progress >= 1) {
            [timer invalidate];
            [panel orderOut:nil];
        } else {
            view.radius = 10 + 55 * progress;
            view.needsDisplay = YES;
        }
    }];
    [[NSRunLoop mainRunLoop] addTimer:animation forMode:NSRunLoopCommonModes];
}

static void observe(NSEvent *event) {
    if (event.type != NSEventTypeFlagsChanged || (event.keyCode != 59 && event.keyCode != 62) ||
        (event.modifierFlags & (NSEventModifierFlagCommand | NSEventModifierFlagShift | NSEventModifierFlagOption))) {
        cancel_taps();
        return;
    }
    if (ctrl_transition((event.modifierFlags & NSEventModifierFlagControl) != 0, (uint64_t)(event.timestamp * 1000))) show_pulse();
}

void ery_locator_stop(void) {
    if (globalMonitor) [NSEvent removeMonitor:globalMonitor];
    if (localMonitor) [NSEvent removeMonitor:localMonitor];
    globalMonitor = localMonitor = nil;
    [animation invalidate];
    animation = nil;
    [panel orderOut:nil];
    panel = nil;
    reset_taps();
}

int ery_locator_start(void) {
    if (localMonitor && globalMonitor) return 1;
    NSEventMask mask = NSEventMaskFlagsChanged | NSEventMaskKeyDown;
    globalMonitor = [NSEvent addGlobalMonitorForEventsMatchingMask:mask handler:^(NSEvent *event) { observe(event); }];
    localMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *event) { observe(event); return event; }];
    if (!localMonitor || !globalMonitor) { ery_locator_stop(); return 0; }
    return 1;
}
