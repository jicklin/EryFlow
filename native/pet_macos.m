#import <AppKit/AppKit.h>
#include "pet_scene.h"

static PetScene scene;
static PetPose pose;
static int dog_skin;
static int painted_skin;
static int painted_home, painted_home_skin;
static NSPanel *cat;
static NSPanel *home_panel;
static NSTimer *ticker;
static PetReminders reminders;
static int reminder_skin;
static NSPanel *reminder_panel;
static NSTimer *reminder_timer;

static uint64_t pet_now(void) { return (uint64_t)(NSProcessInfo.processInfo.systemUptime * 1000); }
static void fill_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    [[NSColor colorWithSRGBRed:(color >> 16)/255.0 green:((color >> 8)&255)/255.0 blue:(color&255)/255.0 alpha:1] setFill];
    NSRectFill(NSMakeRect(col, row, width, height));
}

@interface EryCatView : NSView
@property BOOL displaysHome;
@end
@implementation EryCatView
- (BOOL)isFlipped { return YES; }
- (void)drawRect:(NSRect)dirtyRect {
    [[NSColor clearColor] setFill];
    NSRectFillUsingOperation(dirtyRect, NSCompositingOperationCopy);
    if (self.displaysHome) {
        paint_home(NULL, fill_pixel, scene.home, pose, dog_skin);
        painted_home = scene.home;
        painted_home_skin = dog_skin;
    } else {
        paint_pet(NULL, fill_pixel, pose, dog_skin);
        painted_skin = dog_skin;
    }
}
@end

@interface EryPetReminderView : NSView
@property int card;
@end
@implementation EryPetReminderView
- (BOOL)isFlipped { return YES; }
- (void)drawRect:(NSRect)dirtyRect {
    fill_pixel(NULL, 0, 0, pet_reminder_width, pet_reminder_height, 0x233449);
    fill_pixel(NULL, 0, 0, 4, pet_reminder_height, 0x62d4c3);
    paint_pet(NULL, fill_pixel, (PetPose){0}, reminder_skin);
    NSString *label = self.card == (pet_reminder_rest | pet_reminder_water) ? @"休息一下，喝口水吧！"
        : self.card == pet_reminder_rest ? @"起身休息一下吧！" : @"记得喝口水哦！";
    NSDictionary *style = @{NSFontAttributeName: [NSFont systemFontOfSize:18 weight:NSFontWeightMedium],
                            NSForegroundColorAttributeName: NSColor.whiteColor};
    [label drawAtPoint:NSMakePoint(76, (pet_reminder_height - [label sizeWithAttributes:style].height) / 2)
        withAttributes:style];
}
@end

static NSPanel *create_panel(NSRect frame) {
    NSPanel *panel = [[NSPanel alloc] initWithContentRect:frame styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
    panel.opaque = NO; panel.backgroundColor = NSColor.clearColor; panel.hasShadow = NO;
    panel.hidesOnDeactivate = NO; panel.ignoresMouseEvents = YES; panel.level = NSFloatingWindowLevel;
    panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorFullScreenAuxiliary;
    return panel;
}

static NSPanel *create_overlay(BOOL displays_home) {
    NSRect frame = NSMakeRect(0,0,pet_width,pet_height);
    NSPanel *panel = create_panel(frame);
    EryCatView *view = [[EryCatView alloc] initWithFrame:frame];
    view.displaysHome = displays_home;
    panel.contentView = view;
    return panel;
}

void ery_pet_stop(void) {
    [ticker invalidate]; ticker = nil;
    [home_panel orderOut:nil]; home_panel = nil;
    [cat orderOut:nil]; cat = nil;
    scene = (PetScene){0};
    pose = (PetPose){0};
}

int ery_pet_update(int slot, int count, uint64_t elapsed, int mode, int dog, int home) {
    dog_skin = dog;
    set_scene(&scene, slot, count, elapsed, mode, pet_now());
    scene.home = home;
    if (home && !home_panel) {
        home_panel = create_overlay(YES);
        if (!home_panel) { ery_pet_stop(); return 0; }
    } else if (!home && home_panel) {
        [home_panel orderOut:nil]; home_panel = nil;
    }
    if (ticker) return 1;
    cat = create_overlay(NO);
    if (!cat) { ery_pet_stop(); return 0; }
    ticker = [NSTimer timerWithTimeInterval:1.0/60.0 repeats:YES block:^(NSTimer *timer) {
        PetPose next = pet_pose(scene, pet_now());
        int redraw = !pose.visible || pose.sleeping || !same_sprite(pose, next) || painted_skin != dog_skin;
        int redraw_home = !same_home(pose, next) || painted_home != scene.home || painted_home_skin != dog_skin;
        pose = next;
        if (!home_panel && !pose.visible) { if (cat.visible) [cat orderOut:nil]; return; }
        NSScreen *screen = NSScreen.screens.firstObject;
        if (!screen) {
            if (home_panel.visible) [home_panel orderOut:nil];
            if (cat.visible) [cat orderOut:nil];
            return;
        }
        NSRect work = screen.visibleFrame;
        if (home_panel) {
            NSPoint home_origin = NSMakePoint(NSMinX(work) + (NSWidth(work)-pet_width)*pet_home_position, NSMinY(work)+2);
            if (!NSEqualPoints(home_panel.frame.origin, home_origin)) [home_panel setFrameOrigin:home_origin];
            if (!home_panel.visible) {
                home_panel.contentView.needsDisplay = YES;
                if (cat.visible) [home_panel orderWindow:NSWindowBelow relativeTo:cat.windowNumber];
                else [home_panel orderFrontRegardless];
            } else if (redraw_home) home_panel.contentView.needsDisplay = YES;
        }
        if (!pose.visible || pose.sleeping) { if (cat.visible) [cat orderOut:nil]; return; }
        NSPoint origin = NSMakePoint(NSMinX(work) + (NSWidth(work)-pet_width)*pose.position, NSMinY(work)+2);
        if (!NSEqualPoints(cat.frame.origin, origin)) [cat setFrameOrigin:origin];
        if (!cat.visible) {
            cat.contentView.needsDisplay = YES;
            [cat orderFrontRegardless];
        } else if (redraw) cat.contentView.needsDisplay = YES;
    }];
    [[NSRunLoop mainRunLoop] addTimer:ticker forMode:NSRunLoopCommonModes];
    [ticker fire];
    return 1;
}

static void refresh_reminder(void) {
    EryPetReminderView *view = (EryPetReminderView *)reminder_panel.contentView;
    int card = tick_reminders(&reminders, pet_now());
    if (!card) {
        view.card = 0;
        if (reminder_panel.visible) [reminder_panel orderOut:nil];
        return;
    }
    if (view.card != card || !reminder_panel.visible) {
        NSPoint mouse = NSEvent.mouseLocation;
        NSScreen *screen = NSScreen.screens.firstObject;
        for (NSScreen *candidate in NSScreen.screens) {
            if (NSPointInRect(mouse, candidate.frame)) { screen = candidate; break; }
        }
        if (!screen) return;
        NSRect work = screen.visibleFrame;
        [reminder_panel setFrameOrigin:NSMakePoint(NSMaxX(work) - pet_reminder_width - 18, NSMinY(work) + 18)];
        view.card = card;
        view.needsDisplay = YES;
        [reminder_panel orderFrontRegardless];
    }
}

int ery_pet_reminders_configure(uint32_t rest, uint32_t water, int dog) {
    reminder_skin = dog;
    if (!rest && !water) {
        [reminder_timer invalidate]; reminder_timer = nil;
        [reminder_panel orderOut:nil]; reminder_panel = nil;
        reminders = (PetReminders){0};
        return 1;
    }
    if (!reminder_panel) {
        NSRect frame = NSMakeRect(0, 0, pet_reminder_width, pet_reminder_height);
        reminder_panel = create_panel(frame);
        if (!reminder_panel) return 0;
        reminder_panel.contentView = [[EryPetReminderView alloc] initWithFrame:frame];
        reminder_timer = [NSTimer timerWithTimeInterval:pet_reminder_tick_ms / 1000.0 repeats:YES block:^(NSTimer *timer) {
            refresh_reminder();
        }];
        [[NSRunLoop mainRunLoop] addTimer:reminder_timer forMode:NSRunLoopCommonModes];
    }
    set_reminders(&reminders, rest, water, pet_now());
    refresh_reminder();
    if (reminder_panel.visible) reminder_panel.contentView.needsDisplay = YES;
    return 1;
}
