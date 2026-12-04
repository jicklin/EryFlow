#import <AppKit/AppKit.h>
#include "pet_scene.h"

static PetScene scene;
static PetPose pose;
static int dog_skin;
static NSPanel *cat;
static NSTimer *ticker;

static uint64_t pet_now(void) { return (uint64_t)(NSProcessInfo.processInfo.systemUptime * 1000); }
static void fill_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    [[NSColor colorWithSRGBRed:(color >> 16)/255.0 green:((color >> 8)&255)/255.0 blue:(color&255)/255.0 alpha:1] setFill];
    NSRectFill(NSMakeRect(col, row, width, height));
}

@interface EryCatView : NSView
@end
@implementation EryCatView
- (BOOL)isFlipped { return YES; }
- (void)drawRect:(NSRect)dirtyRect {
    [[NSColor clearColor] setFill];
    NSRectFillUsingOperation(dirtyRect, NSCompositingOperationCopy);
    paint_pet(NULL, fill_pixel, pose, dog_skin);
}
@end

void ery_pet_stop(void) {
    [ticker invalidate]; ticker = nil;
    [cat orderOut:nil]; cat = nil;
    scene = (PetScene){0};
}

int ery_pet_update(int slot, int count, uint64_t elapsed, int mode, int dog) {
    dog_skin = dog;
    set_scene(&scene, slot, count, elapsed, mode, pet_now());
    if (ticker) return 1;
    NSRect frame = NSMakeRect(0,0,pet_width,pet_height);
    cat = [[NSPanel alloc] initWithContentRect:frame styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
    if (!cat) return 0;
    cat.opaque = NO; cat.backgroundColor = NSColor.clearColor; cat.hasShadow = NO;
    cat.hidesOnDeactivate = NO; cat.ignoresMouseEvents = YES; cat.level = NSFloatingWindowLevel;
    cat.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorFullScreenAuxiliary;
    cat.contentView = [[EryCatView alloc] initWithFrame:frame];
    ticker = [NSTimer timerWithTimeInterval:0.05 repeats:YES block:^(NSTimer *timer) {
        pose = pet_pose(scene, pet_now());
        NSScreen *screen = NSScreen.screens.firstObject;
        if (!pose.visible || !screen) { if (cat.visible) [cat orderOut:nil]; return; }
        NSRect work = screen.visibleFrame;
        [cat setFrameOrigin:NSMakePoint(NSMinX(work) + (NSWidth(work)-pet_width)*pose.position, NSMinY(work)+2)];
        if (!cat.visible) [cat orderFrontRegardless];
        cat.contentView.needsDisplay = YES;
    }];
    [[NSRunLoop mainRunLoop] addTimer:ticker forMode:NSRunLoopCommonModes];
    return 1;
}
