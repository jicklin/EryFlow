#import <AppKit/AppKit.h>
#include "pet_scene.h"
#include "pet_theater.h"

static PetScene scene;
static PetPose pose;
static PetPat pat;
static BOOL pet_clickable;
static int painted_skin;
static int painted_home, painted_home_skin;
static int news_badge;
static NSPanel *cat;
static NSPanel *home_panel;
static NSTimer *ticker;
static PetReminders reminders;
static int reminder_skin;
static NSPanel *reminder_panel;
static NSTimer *reminder_timer;
static PetTheater theater;
static NSPanel *theater_panel;
static NSTimer *theater_timer;
static NSPanel *lounge_panel;
static NSTimer *lounge_timer;
static int lounge_stock, lounge_left, lounge_frame;
static uint64_t lounge_started;

static uint64_t pet_now(void) { return (uint64_t)(NSProcessInfo.processInfo.systemUptime * 1000); }
static void fill_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    [[NSColor colorWithSRGBRed:(color >> 16)/255.0 green:((color >> 8)&255)/255.0 blue:(color&255)/255.0 alpha:1] setFill];
    NSRectFill(NSMakeRect(col, row, width, height));
}

static BOOL hits_pet(NSPoint point) {
    return point.x >= 0 && point.x < pet_width && point.y >= 0 && point.y < pet_height
        && pet_hit(pose, scene.skin, (int)point.x, (int)point.y);
}

@interface EryPetPanel : NSPanel
@end
@implementation EryPetPanel
- (BOOL)canBecomeKeyWindow { return NO; }
- (BOOL)canBecomeMainWindow { return NO; }
@end

@interface EryCatView : NSView
@property BOOL displaysHome;
@property BOOL petPressed;
@end
@implementation EryCatView
- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return !self.displaysHome && pet_clickable; }
- (void)mouseDown:(NSEvent *)event {
    self.petPressed = !self.displaysHome && pet_clickable
        && pet_can_pat(scene, pose, pet_now())
        && hits_pet([self convertPoint:event.locationInWindow fromView:nil]);
}
- (void)mouseUp:(NSEvent *)event {
    BOOL pressed = self.petPressed;
    self.petPressed = NO;
    if (pressed && pet_clickable && hits_pet([self convertPoint:event.locationInWindow fromView:nil])
        && pet_pat(&pat, scene, pose, pet_now())) [ticker fire];
}
- (void)rightMouseUp:(NSEvent *)event {
    if (pet_todo_handler && !self.displaysHome && pet_clickable && pet_can_pat(scene, pose, pet_now())
        && hits_pet([self convertPoint:event.locationInWindow fromView:nil])) pet_todo_handler();
}
- (void)drawRect:(NSRect)dirtyRect {
    [[NSColor clearColor] setFill];
    NSRectFillUsingOperation(dirtyRect, NSCompositingOperationCopy);
    if (self.displaysHome) {
        paint_home(NULL, fill_pixel, scene.home, pose, scene.skin);
        if (news_badge) paint_news_badge(NULL, fill_pixel);
        painted_home = scene.home;
        painted_home_skin = scene.skin;
    } else {
        paint_pet(NULL, fill_pixel, pose, scene.skin);
        painted_skin = scene.skin;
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
    NSPanel *panel = [[EryPetPanel alloc] initWithContentRect:frame styleMask:NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel backing:NSBackingStoreBuffered defer:NO];
    panel.opaque = NO; panel.backgroundColor = NSColor.clearColor; panel.hasShadow = NO;
    panel.hidesOnDeactivate = NO; panel.ignoresMouseEvents = YES; panel.level = NSFloatingWindowLevel;
    panel.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces | NSWindowCollectionBehaviorFullScreenAuxiliary;
    panel.animationBehavior = NSWindowAnimationBehaviorNone;
    return panel;
}

static void move_panel(NSPanel *panel, NSPoint origin) {
    NSRect frame = panel.frame;
    if (NSEqualPoints(frame.origin, origin)) return;
    frame.origin = origin;
    // The pet timer already animates movement. Avoid starting AppKit animations on its ticks.
    [panel setFrame:frame display:NO animate:NO];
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
    pat = (PetPat){0};
}

void ery_pet_set_news_badge(int unread) {
    if (news_badge == unread) return;
    news_badge = unread;
    home_panel.contentView.needsDisplay = YES;
}

static void update_pet_clickthrough(uint64_t now) {
    EryCatView *view = (EryCatView *)cat.contentView;
    BOOL interactive = pet_clickable && cat.visible && pet_can_pat(scene, pose, now);
    if (!interactive) view.petPressed = NO;
    BOOL through = YES;
    if (interactive) {
        NSPoint point = [cat convertPointFromScreen:NSEvent.mouseLocation];
        through = !hits_pet([view convertPoint:point fromView:nil]);
    }
    if (cat.ignoresMouseEvents != through) cat.ignoresMouseEvents = through;
}

int ery_pet_update(int slot, int count, uint64_t elapsed, int mode, int skin, int home, int home_percent, int clickable) {
    BOOL changed = pet_clickable != (clickable != 0);
    pet_clickable = clickable != 0;
    if (!pet_clickable) pat.ends = 0;
    set_scene(&scene, slot, count, elapsed, mode, pet_now());
    scene.skin = skin;
    scene.home = home;
    scene.home_percent = home_percent;
    if (home && !home_panel) {
        home_panel = create_overlay(YES);
        if (!home_panel) { ery_pet_stop(); return 0; }
    } else if (!home && home_panel) {
        [home_panel orderOut:nil]; home_panel = nil;
    }
    if (ticker) {
        if (changed) [ticker fire];
        return 1;
    }
    cat = create_overlay(NO);
    if (!cat) { ery_pet_stop(); return 0; }
    ticker = [NSTimer timerWithTimeInterval:1.0/60.0 repeats:YES block:^(NSTimer *timer) {
        uint64_t now = pet_now();
        PetPose next = pat_pose(&pat, scene, now);
        int redraw = !pose.visible || pose.sleeping || !same_sprite(pose, next) || painted_skin != scene.skin;
        int redraw_home = !same_home(pose, next) || painted_home != scene.home || painted_home_skin != scene.skin;
        pose = next;
        if (!home_panel && !pose.visible) {
            if (cat.visible) [cat orderOut:nil];
            update_pet_clickthrough(now);
            return;
        }
        NSScreen *screen = NSScreen.screens.firstObject;
        if (!screen) {
            if (home_panel.visible) [home_panel orderOut:nil];
            if (cat.visible) [cat orderOut:nil];
            update_pet_clickthrough(now);
            return;
        }
        NSRect work = screen.visibleFrame;
        if (home_panel) {
            NSPoint home_origin = NSMakePoint(NSMinX(work) + (NSWidth(work)-pet_width)*pet_home_position(scene), NSMinY(work)+2);
            move_panel(home_panel, home_origin);
            if (!home_panel.visible) {
                home_panel.contentView.needsDisplay = YES;
                if (cat.visible) [home_panel orderWindow:NSWindowBelow relativeTo:cat.windowNumber];
                else [home_panel orderFrontRegardless];
            } else if (redraw_home) home_panel.contentView.needsDisplay = YES;
        }
        if (!pose.visible || pose.sleeping) {
            if (cat.visible) [cat orderOut:nil];
            update_pet_clickthrough(now);
            return;
        }
        NSPoint origin = NSMakePoint(NSMinX(work) + (NSWidth(work)-pet_width)*pose.position, NSMinY(work)+2);
        move_panel(cat, origin);
        if (!cat.visible) {
            cat.contentView.needsDisplay = YES;
            [cat orderFrontRegardless];
        } else if (redraw) cat.contentView.needsDisplay = YES;
        update_pet_clickthrough(now);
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
        move_panel(reminder_panel, NSMakePoint(NSMaxX(work) - pet_reminder_width - 18, NSMinY(work) + 18));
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

@interface EryPetTheaterView : NSView
@property BOOL lounge;
@end
@implementation EryPetTheaterView
- (BOOL)isFlipped { return YES; }
- (void)drawRect:(NSRect)dirtyRect {
    [[NSColor clearColor] setFill];
    NSRectFillUsingOperation(dirtyRect, NSCompositingOperationCopy);
    if (self.lounge) paint_lounge(NULL, fill_pixel, lounge_stock, lounge_left, lounge_frame);
    else paint_theater(NULL, fill_pixel, theater, pet_now());
}
@end

void ery_pet_theater_stop(void) {
    [theater_timer invalidate]; theater_timer = nil;
    [theater_panel orderOut:nil]; theater_panel = nil;
}

int ery_pet_theater_play(int story, int role, int dog, int left) {
    ery_pet_theater_stop();
    NSScreen *screen = NSScreen.screens.firstObject;
    if (!theater_at_edge(story)) {
        NSPoint mouse = NSEvent.mouseLocation;
        for (NSScreen *candidate in NSScreen.screens) {
            if (NSPointInRect(mouse, candidate.frame)) { screen = candidate; break; }
        }
    }
    if (!screen) return 0;
    NSRect frame = NSMakeRect(0, 0, theater_width, theater_height);
    theater_panel = create_panel(frame);
    if (!theater_panel) return 0;
    theater = (PetTheater){story, role, dog, pet_now(), left};
    theater_panel.contentView = [[EryPetTheaterView alloc] initWithFrame:frame];
    NSRect work = screen.visibleFrame;
    int inset = theater_at_edge(story) ? 0 : 18;
    BOOL from_left = (role == theater_guest) != (left != 0);
    CGFloat col = from_left ? NSMinX(work) + inset : NSMaxX(work) - theater_width - inset;
    move_panel(theater_panel, NSMakePoint(col, NSMinY(work) + pet_reminder_height + 36));
    [theater_panel orderFrontRegardless];
    theater_timer = [NSTimer timerWithTimeInterval:theater_tick_ms / 1000.0 repeats:YES block:^(NSTimer *timer) {
        if (theater_live(theater, pet_now())) theater_panel.contentView.needsDisplay = YES;
        else ery_pet_theater_stop();
    }];
    [[NSRunLoop mainRunLoop] addTimer:theater_timer forMode:NSRunLoopCommonModes];
    return 1;
}

int ery_pet_lounge_set(int stock, int left) {
    if (!stock) {
        [lounge_timer invalidate]; lounge_timer = nil;
        [lounge_panel orderOut:nil]; lounge_panel = nil;
        return 1;
    }
    NSScreen *screen = NSScreen.screens.firstObject;
    if (!screen) return 0;
    if (!lounge_panel) {
        NSRect frame = NSMakeRect(0, 0, theater_width, theater_height);
        lounge_panel = create_panel(frame);
        if (!lounge_panel) return 0;
        EryPetTheaterView *view = [[EryPetTheaterView alloc] initWithFrame:frame];
        view.lounge = YES;
        lounge_panel.contentView = view;
        lounge_started = pet_now();
        lounge_frame = 0;
        lounge_timer = [NSTimer timerWithTimeInterval:lounge_tick_ms / 1000.0 repeats:YES block:^(NSTimer *timer) {
            int next = theater_panel && theater.role == theater_guest && theater_at_edge(theater.story)
                ? 0 : lounge_visit_frame(lounge_stock, pet_now() - lounge_started);
            if (next != lounge_frame) {
                lounge_frame = next;
                lounge_panel.contentView.needsDisplay = YES;
            }
        }];
        [[NSRunLoop mainRunLoop] addTimer:lounge_timer forMode:NSRunLoopCommonModes];
    }
    lounge_stock = stock;
    lounge_left = left;
    NSRect work = screen.visibleFrame;
    CGFloat col = left ? NSMaxX(work) - theater_width : NSMinX(work);
    move_panel(lounge_panel, NSMakePoint(col, NSMinY(work) + pet_reminder_height + 36));
    lounge_panel.contentView.needsDisplay = YES;
    [lounge_panel orderFrontRegardless];
    return 1;
}
