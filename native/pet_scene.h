#include <stdint.h>

enum { pet_width = 72, pet_height = 48, walk_ms = 12000, delivery_ms = 1300, nap_ms = 1800 };
enum { roaming, carrying_out, carrying_in, returning };
enum { pet_home_none, pet_home_box, pet_home_kennel };
enum { pet_reminder_rest = 1, pet_reminder_water = 2 };
enum { pet_reminder_width = 290, pet_reminder_height = 58, pet_reminder_tick_ms = 1000, pet_reminder_show_ms = 10000 };
static const double pet_home_position = 0.78;
typedef struct { double position; int visible, left, envelope, step, sleeping; } PetPose;
typedef struct { int slot, count, mode, correction, home; uint64_t anchor, elapsed, change; } PetScene;
typedef struct { uint32_t minutes; uint64_t deadline; } PetReminderClock;
typedef struct { PetReminderClock rest, water; uint64_t hide_at; int visible; } PetReminders;

static int set_reminder_clock(PetReminderClock *clock, uint32_t minutes, uint64_t now) {
    if (clock->minutes == minutes) return 0;
    clock->minutes = minutes;
    clock->deadline = now + (uint64_t)minutes * 60000;
    return 1;
}

static void set_reminders(PetReminders *reminders, uint32_t rest, uint32_t water, uint64_t now) {
    if (set_reminder_clock(&reminders->rest, rest, now)) reminders->visible &= ~pet_reminder_rest;
    if (set_reminder_clock(&reminders->water, water, now)) reminders->visible &= ~pet_reminder_water;
}

static int reminder_due(PetReminderClock *clock, uint64_t now) {
    if (!clock->minutes || now < clock->deadline) return 0;
    clock->deadline = now + (uint64_t)clock->minutes * 60000;
    return 1;
}

static int tick_reminders(PetReminders *reminders, uint64_t now) {
    if (now >= reminders->hide_at) reminders->visible = 0;
    int due = 0;
    if (reminder_due(&reminders->rest, now)) due |= pet_reminder_rest;
    if (reminder_due(&reminders->water, now)) due |= pet_reminder_water;
    if (due) {
        reminders->visible |= due;
        reminders->hide_at = now + pet_reminder_show_ms;
    }
    return reminders->visible;
}

static uint64_t scene_clock(const PetScene *scene, uint64_t now) {
    uint64_t delta = now - scene->anchor;
    uint64_t budget = delta / 8;
    uint64_t correction = (uint64_t)(scene->correction < 0 ? -scene->correction : scene->correction);
    if (correction > budget) correction = budget;
    if (scene->correction < 0) delta -= correction;
    else delta += correction;
    return UINT64_MAX - scene->elapsed < delta ? UINT64_MAX : scene->elapsed + delta;
}

static void set_scene(PetScene *scene, int slot, int count, uint64_t elapsed, int mode, uint64_t now) {
    if (mode != scene->mode) scene->change = now;
    uint64_t predicted = scene_clock(scene, now);
    uint64_t difference = predicted > elapsed ? predicted - elapsed : elapsed - predicted;
    if (count > 0 && count == scene->count && slot == scene->slot && difference <= 500) {
        scene->correction = predicted > elapsed ? -(int)difference : (int)difference;
        elapsed = predicted;
    } else {
        scene->correction = 0;
    }
    scene->slot = slot;
    scene->count = count;
    scene->elapsed = elapsed;
    scene->anchor = now;
    scene->mode = mode;
}

static PetPose pet_pose(PetScene scene, uint64_t now) {
    PetPose pose = {0};
    uint64_t age = now - scene.change;
    if (scene.mode == carrying_out || scene.mode == carrying_in || (scene.mode == returning && age < delivery_ms)) {
        double progress = age >= delivery_ms ? 1.0 : (double)age / delivery_ms;
        pose.envelope = scene.mode != returning;
        pose.left = scene.mode == returning;
        pose.visible = scene.mode != carrying_out || age < delivery_ms;
        pose.position = scene.mode == carrying_out ? 0.65 + 0.35 * progress : scene.mode == returning ? 1.0 - 0.35 * progress : 0.25 * progress;
    } else if (scene.count > 0 && scene.slot >= 0 && scene.slot < scene.count) {
        uint64_t clock = scene_clock(&scene, now);
        int segment = (int)((clock / walk_ms) % (2 * scene.count));
        pose.left = segment >= scene.count;
        pose.visible = (pose.left ? 2 * scene.count - 1 - segment : segment) == scene.slot;
        double time = (double)(clock % walk_ms);
        double progress = time / walk_ms;
        if (scene.home && pose.visible) {
            double distance = pose.left ? 1.0 - pet_home_position : pet_home_position;
            double arrival = distance * (walk_ms - nap_ms);
            if (time >= arrival && time < arrival + nap_ms) {
                pose.sleeping = 1;
                pose.position = pet_home_position;
                pose.step = (int)(time - arrival) / 600;
                return pose;
            }
            progress = (time < arrival ? time : time - nap_ms) / (walk_ms - nap_ms);
        }
        pose.position = pose.left ? 1.0 - progress : progress;
    }
    pose.step = (int)((now / 160) % 2);
    return pose;
}

static int same_sprite(PetPose first, PetPose second) {
    return first.left == second.left && first.envelope == second.envelope && first.step == second.step;
}

static int same_home(PetPose first, PetPose second) {
    return first.sleeping == second.sleeping && (!first.sleeping || first.step == second.step);
}

typedef void (*PetRect)(void *, int, int, int, int, unsigned);

static void paint_home(void *canvas, PetRect rect, int style, PetPose pose, int dog) {
    const unsigned ink = 0x3b2931;
    if (style == pet_home_kennel) {
        rect(canvas, 13, 18, 46, 28, ink);
        rect(canvas, 16, 20, 40, 23, 0xc28b66);
        rect(canvas, 20, 28, 32, 15, 0x513746);
        for (int row = 0; row < 5; ++row) {
            rect(canvas, 29-row*5, 7+row*3, 14+row*10, 3, 0x9b4657);
        }
        rect(canvas, 6, 22, 60, 3, ink);
    } else {
        rect(canvas, 12, 25, 48, 21, ink);
        rect(canvas, 15, 28, 42, 15, 0xaf8057);
        rect(canvas, 15, 28, 42, 8, 0x63463f);
        rect(canvas, 8, 23, 8, 5, 0xc79568);
        rect(canvas, 56, 23, 8, 5, 0xc79568);
    }
    if (pose.sleeping) {
        const unsigned fur = dog ? 0xd89b60 : 0xffac63;
        rect(canvas, 21, 34, 30, 8, ink);
        rect(canvas, 24, 31, 17, 8, fur);
        rect(canvas, 39, 33, 10, 7, fur);
        if (dog) {
            rect(canvas, 38, 32, 4, 7, 0x875638);
        } else {
            rect(canvas, 39, 30, 3, 4, fur);
            rect(canvas, 46, 31, 3, 3, fur);
        }
        rect(canvas, 44, 36, 3, 1, ink);
    }
    if (style == pet_home_box) {
        rect(canvas, 14, 39, 44, 5, 0xc79568);
        rect(canvas, 33, 39, 6, 5, 0xe4bb83);
    }
    if (pose.sleeping) {
        int col = 54 + pose.step * 3;
        int row = 24 - pose.step * 5;
        rect(canvas, col, row, 7, 2, 0x7ee1d1);
        rect(canvas, col + 3, row + 2, 2, 2, 0x7ee1d1);
        rect(canvas, col, row + 4, 7, 2, 0x7ee1d1);
    }
}

static void paint_pet(void *canvas, PetRect rect, PetPose pose, int dog) {
    static const char *cat_body[] = {
        "            #   #    ", "           #o# #o#   ", "           #oo#oo#   ",
        " #         #ooooo#   ", "#o#       #oo#oo#o#  ", "#o# #######ooooooo#  ",
        " #o#oooooo#ooowww#   ", "  #ooOoOooooowww#    ", "   #oooooooottt#     ",
        "   #oooooooooo#      ", "    ##########       "
    };
    static const char *dog_body[] = {
        "             #####", "           ##OOooo#", "           #OOOoooo#",
        "           #OOOo#oo#", "           #OOOoooww##", "    ########OOoowwww##",
        "   #oooOOOoo#O#owww##", "   #oooOOOoooott###", "   #oooooooooww#",
        "    #ooowwwwww#", "     #########"
    };
    const char **body = dog ? dog_body : cat_body;
    const unsigned ink = 0x3b2931, fur = dog ? 0xd89b60 : 0xffac63, paper = 0xffecd3;
    if (dog) {
        for (int segment = 0; segment < 4; ++segment) {
            int col = 4 - segment;
            int row = 6 - (pose.step ? segment : segment/2);
            rect(canvas, (pose.left ? 20-col : col)*3, 3+row*3, 6, 5, ink);
            rect(canvas, (pose.left ? 20-col : col)*3+1, 4+row*3, 4, 3, fur);
        }
    }
    for (int row = 0; row < 11; ++row) {
        for (int col = 0; body[row][col]; ++col) {
            char cell = body[row][col];
            if (cell == ' ') continue;
            unsigned color = cell == '#' ? ink : cell == 'w' ? paper : cell == 't' ? 0x42cfbc : cell == 'O' ? (dog ? 0x875638 : 0xc16d44) : fur;
            rect(canvas, (pose.left ? 21-col : col)*3, 3+row*3, 3, 3, color);
        }
    }
    for (int leg = 0; leg < 2; ++leg) {
        int foot = 5 + leg*7 + (pose.step == leg ? 1 : 0);
        rect(canvas, (pose.left ? 20-foot : foot)*3, 35, 6, pose.step == leg ? 5 : 8, ink);
    }
    if (pose.envelope) {
        int edge = pose.left ? 0 : 49;
        rect(canvas, edge, 22, 21, 15, ink);
        rect(canvas, edge+2, 24, 17, 11, paper);
        for (int fold = 0; fold < 3; ++fold) {
            rect(canvas, edge+2+fold*3, 24+fold*2, 3, 2, 0xb48b72);
            rect(canvas, edge+16-fold*3, 24+fold*2, 3, 2, 0xb48b72);
        }
    }
}
