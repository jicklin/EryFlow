#define GL_SILENCE_DEPRECATION
#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <dispatch/dispatch.h>
#include <stdbool.h>

@interface EryDisplayDescriptor : NSObject
@property(nonatomic) unsigned int vendorID;
@property(nonatomic) unsigned int productID;
@property(nonatomic) unsigned int serialNum;
@property(nonatomic) unsigned int serialNumber;
@property(nonatomic) unsigned int maxPixelsWide;
@property(nonatomic) unsigned int maxPixelsHigh;
@property(nonatomic) CGPoint redPrimary;
@property(nonatomic) CGPoint greenPrimary;
@property(nonatomic) CGPoint bluePrimary;
@property(nonatomic) CGPoint whitePoint;
@property(nonatomic) CGSize sizeInMillimeters;
@property(nonatomic, copy) NSString *name;
@property(nonatomic, strong) dispatch_queue_t queue;
@end

@interface EryDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)rate;
@end

@interface EryDisplaySettings : NSObject
@property(nonatomic) unsigned int hiDPI;
@property(nonatomic, copy) NSArray *modes;
@end

@interface EryVirtualDisplay : NSObject
- (instancetype)initWithDescriptor:(EryDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(EryDisplaySettings *)settings;
@property(nonatomic, readonly) CGDirectDisplayID displayID;
@end

static EryVirtualDisplay *createVirtualScreen(void) {
    EryDisplayDescriptor *descriptor = [NSClassFromString(@"CGVirtualDisplayDescriptor") new];
    descriptor.queue = dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
    descriptor.name = @"EryFlow 1080p";
    descriptor.vendorID = 0x4552;
    descriptor.productID = 1080;
    const unsigned int serial = 0x45525901;
    if ([descriptor respondsToSelector:@selector(setSerialNum:)]) descriptor.serialNum = serial;
    if ([descriptor respondsToSelector:@selector(setSerialNumber:)]) descriptor.serialNumber = serial;
    descriptor.maxPixelsWide = 1920;
    descriptor.maxPixelsHigh = 1080;
    descriptor.redPrimary = CGPointMake(0.64, 0.33);
    descriptor.greenPrimary = CGPointMake(0.30, 0.60);
    descriptor.bluePrimary = CGPointMake(0.15, 0.06);
    descriptor.whitePoint = CGPointMake(0.3127, 0.3290);
    descriptor.sizeInMillimeters = CGSizeMake(530, 298);
    EryDisplayMode *mode = [(EryDisplayMode *)[NSClassFromString(@"CGVirtualDisplayMode") alloc]
        initWithWidth:1920 height:1080 refreshRate:60.0];
    EryDisplaySettings *settings = [NSClassFromString(@"CGVirtualDisplaySettings") new];
    if (!descriptor || !mode || !settings) return nil;
    settings.hiDPI = 0;
    settings.modes = @[mode];
    EryVirtualDisplay *display = [(EryVirtualDisplay *)[NSClassFromString(@"CGVirtualDisplay") alloc] initWithDescriptor:descriptor];
    return [display applySettings:settings] && display.displayID ? display : nil;
}

static NSScreen *builtinScreen(void) {
    for (NSScreen *screen in NSScreen.screens) {
        CGDirectDisplayID display = [screen.deviceDescription[@"NSScreenNumber"] unsignedIntValue];
        if (CGDisplayIsBuiltin(display)) return screen;
    }
    return nil;
}

static NSPanel *sessionPanel(NSRect frame) {
    NSPanel *panel = [[NSPanel alloc] initWithContentRect:frame
        styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel
        backing:NSBackingStoreBuffered defer:NO];
    panel.releasedWhenClosed = NO;
    panel.hidesOnDeactivate = NO;
    panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces |
        NSWindowCollectionBehaviorFullScreenAuxiliary | NSWindowCollectionBehaviorStationary;
    panel.backgroundColor = NSColor.blackColor;
    panel.opaque = YES;
    panel.hasShadow = NO;
    panel.level = NSScreenSaverWindowLevel;
    return panel;
}

@interface EryRemoteDisplay : NSObject
@property(nonatomic, strong) EryVirtualDisplay *virtualScreen;
@property(nonatomic, strong) NSPanel *cover;
@property(nonatomic, strong) NSPanel *controls;
@property(nonatomic, strong) id activity;
@property(nonatomic) BOOL stopped;
@end

@implementation EryRemoteDisplay
- (void)stopSharing:(id)sender {
    self.stopped = YES;
}
- (void)screenChanged:(NSNotification *)notification {
    NSScreen *screen = builtinScreen();
    if (!screen) {
        self.stopped = YES;
        return;
    }
    [self.cover setFrame:screen.frame display:YES];
    [self.controls setFrameOrigin:NSMakePoint(NSMidX(screen.frame) - 144, NSMaxY(screen.visibleFrame) - 64)];
}
- (BOOL)coverScreen {
    NSScreen *screen = builtinScreen();
    if (!screen) return NO;
    self.cover = sessionPanel(screen.frame);
    self.cover.ignoresMouseEvents = YES;
    self.controls = sessionPanel(NSMakeRect(0, 0, 288, 44));
    self.controls.level = NSScreenSaverWindowLevel + 1;
    NSButton *button = [NSButton buttonWithTitle:@"EryFlow 正在共享 · 结束共享" target:self action:@selector(stopSharing:)];
    button.frame = self.controls.contentView.bounds;
    [self.controls.contentView addSubview:button];
    [self screenChanged:nil];
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(screenChanged:)
        name:NSApplicationDidChangeScreenParametersNotification object:nil];
    [self.cover orderFrontRegardless];
    [self.controls orderFrontRegardless];
    return self.cover.isVisible && self.controls.isVisible && self.cover.windowNumber > 0 && self.controls.windowNumber > 0;
}
- (void)dealloc {
    [NSNotificationCenter.defaultCenter removeObserver:self];
    [self.controls orderOut:nil];
    [self.cover orderOut:nil];
    if (_activity) [NSProcessInfo.processInfo endActivity:_activity];
}
@end

void *ery_remote_display_open(bool useVirtual, bool cover, uint32_t *display, uint32_t *excluded) {
    if (!NSThread.isMainThread) return NULL;
    @try {
        EryRemoteDisplay *session = [EryRemoteDisplay new];
        if (useVirtual) {
            session.virtualScreen = createVirtualScreen();
            if (!session.virtualScreen) return NULL;
            *display = session.virtualScreen.displayID;
        }
        if (cover) {
            if (![session coverScreen]) return NULL;
            *excluded = (uint32_t)session.cover.windowNumber;
        }
        session.activity = [NSProcessInfo.processInfo beginActivityWithOptions:
            NSActivityIdleDisplaySleepDisabled | NSActivityIdleSystemSleepDisabled reason:@"EryFlow 远程共享"];
        return (__bridge_retained void *)session;
    } @catch (NSException *exception) {
        return NULL;
    }
}

bool ery_remote_display_stopped(void *handle) {
    EryRemoteDisplay *session = (__bridge EryRemoteDisplay *)handle;
    return session.stopped || (session.cover && (!session.cover.isVisible || !session.controls.isVisible));
}

bool ery_remote_display_extended(uint32_t display) {
    return CGDisplayIsActive(display) && !CGDisplayIsInMirrorSet(display);
}

static bool mainSurfaceNeedsRefresh;

void ery_remote_display_close(void *handle) {
    EryRemoteDisplay *session = (__bridge_transfer EryRemoteDisplay *)handle;
    [session.controls orderOut:nil];
    [session.cover orderOut:nil];
    mainSurfaceNeedsRefresh = true;
}

bool ery_refresh_main_surface(void *handle) {
    if (!NSThread.isMainThread || !handle) return false;
    NSView *view = (__bridge NSView *)handle;
    NSWindow *window = view.window;
    if (!window.isVisible || window.isMiniaturized || !window.screen || NSIsEmptyRect(view.bounds)) return false;

    static CGFloat lastScale;
    CGFloat scale = window.backingScaleFactor;
    if (lastScale > 0 && lastScale != scale) mainSurfaceNeedsRefresh = true;
    lastScale = scale;
    if (!mainSurfaceNeedsRefresh) return false;

    NSOpenGLContext *context = NSOpenGLContext.currentContext;
    if (context.view != view) return false;
    [context clearDrawable];
    [view setWantsBestResolutionOpenGLSurface:YES];
    [context setView:view];
    [context update];
    mainSurfaceNeedsRefresh = false;
    return true;
}
