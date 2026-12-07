#include <stdint.h>

enum { pet_width = 72, pet_height = 48, walk_ms = 12000, delivery_ms = 1300, nap_ms = 1800 };
enum { roaming, carrying_out, carrying_in, returning };
enum { pet_home_none, pet_home_box, pet_home_kennel, pet_home_cushion };
enum { pet_skin_cat, pet_skin_dog, pet_skin_ducks };
enum { duck_waddle, duck_peck, duck_catch_up, duck_flap };
enum { duckling_count = 3, duck_action_frame_ms = 90, duck_action_frames = 10 };
enum { pat_ms = 880, pat_resume_ms = 360, pat_step_ms = 110 };
enum { pet_reminder_rest = 1, pet_reminder_water = 2 };
enum { pet_reminder_width = 290, pet_reminder_height = 58, pet_reminder_tick_ms = 1000, pet_reminder_show_ms = 10000 };
typedef struct { double position; int visible, left, envelope, step, sleeping, reaction, duck_action, duck_actor, duck_frame; } PetPose;
typedef struct { int slot, count, mode, correction, home, home_percent, skin; uint64_t anchor, elapsed, change; uint32_t duck_seed; } PetScene;
typedef struct { uint64_t ends; double position; int left; } PetPat;
typedef struct { uint32_t minutes; uint64_t deadline; } PetReminderClock;
typedef struct { PetReminderClock rest, water; uint64_t hide_at; int visible; } PetReminders;

static double pet_home_position(PetScene scene) {
    return scene.home_percent > 0 && scene.home_percent <= 100
        ? scene.home_percent / 100.0 : 0.78;
}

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
    if (!scene->duck_seed) scene->duck_seed = (uint32_t)now | 1u;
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

static void set_duck_action(PetPose *pose, uint64_t clock, uint32_t seed) {
    uint64_t segment = clock / walk_ms;
    uint32_t choice = ((uint32_t)segment ^ (uint32_t)(segment >> 32)) + seed * 0x9e3779b9u;
    choice ^= choice >> 16;
    choice *= 0x85ebca6bu;
    choice ^= choice >> 13;
    choice *= 0xc2b2ae35u;
    choice ^= choice >> 16;
    if (choice % 4u == 0) return;
    int age = (int)(clock % walk_ms) - (1600 + (int)((choice >> 8) % 7900u));
    if (age < 0 || age >= duck_action_frame_ms * duck_action_frames) return;
    pose->duck_action = duck_peck + (int)((choice >> 2) % 3u);
    pose->duck_actor = (int)((choice >> 24) % duckling_count);
    pose->duck_frame = age / duck_action_frame_ms;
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
            double home_position = pet_home_position(scene);
            double distance = pose.left ? 1.0 - home_position : home_position;
            double arrival = distance * (walk_ms - nap_ms);
            if (time >= arrival && time < arrival + nap_ms) {
                pose.sleeping = 1;
                pose.position = home_position;
                pose.step = (int)(time - arrival) / 300;
                return pose;
            }
            progress = (time < arrival ? time : time - nap_ms) / (walk_ms - nap_ms);
        }
        pose.position = pose.left ? 1.0 - progress : progress;
        if (scene.skin == pet_skin_ducks && scene.mode == roaming && pose.visible)
            set_duck_action(&pose, clock, scene.duck_seed);
    }
    pose.step = (int)((now / 160) % 2);
    return pose;
}

static int pet_can_pat(PetScene scene, PetPose pose, uint64_t now) {
    PetPose current = pet_pose(scene, now);
    return scene.mode == roaming && pose.visible && !pose.sleeping && !pose.reaction
        && current.visible && !current.sleeping && current.left == pose.left;
}

static int pet_pat(PetPat *pat, PetScene scene, PetPose pose, uint64_t now) {
    if (pat->ends > now || !pet_can_pat(scene, pose, now)) return 0;
    pat->ends = now + pat_ms;
    pat->position = pose.position;
    pat->left = pose.left;
    return 1;
}

static PetPose pat_pose(PetPat *pat, PetScene scene, uint64_t now) {
    PetPose pose = pet_pose(scene, now);
    if (now >= pat->ends || scene.mode != roaming || !pose.visible || pose.sleeping || pose.left != pat->left) {
        pat->ends = 0;
        return pose;
    }
    uint64_t remaining = pat->ends - now;
    double moving = remaining >= pat_resume_ms ? 0.0 : 1.0 - (double)remaining / pat_resume_ms;
    moving = moving * moving * (3 - 2 * moving);
    pose.position = pat->position + (pose.position - pat->position) * moving;
    pose.reaction = 1 + (int)((pat_ms - remaining) / pat_step_ms);
    pose.step = pose.reaction % 2;
    return pose;
}

static int same_sprite(PetPose first, PetPose second) {
    return first.left == second.left && first.envelope == second.envelope && first.step == second.step
        && first.reaction == second.reaction && first.duck_action == second.duck_action
        && first.duck_actor == second.duck_actor && first.duck_frame == second.duck_frame;
}

static int same_home(PetPose first, PetPose second) {
    return first.sleeping == second.sleeping && (!first.sleeping || first.step == second.step);
}

typedef void (*PetRect)(void *, int, int, int, int, unsigned);

static void paint_news_badge(void *canvas, PetRect rect) {
    rect(canvas, 58, 9, 10, 6, 0x543044);
    rect(canvas, 60, 7, 6, 10, 0x543044);
    rect(canvas, 60, 9, 6, 6, 0xf56373);
    rect(canvas, 61, 9, 2, 2, 0xffb4b0);
}

static void paint_home(void *canvas, PetRect rect, int style, PetPose pose, int skin) {
    const unsigned ink = 0x3b2931;
    if (!style) return;
    rect(canvas, 9, 44, 54, 3, 0x524050);
    rect(canvas, 13, 42, 46, 2, 0x524050);
    if (style == pet_home_kennel) {
        rect(canvas, 11, 19, 50, 25, ink);
        rect(canvas, 13, 22, 46, 20, 0xb87e56);
        for (int row = 27; row < 42; row += 5) {
            rect(canvas, 13, row, 46, 1, 0x955b49);
        }
        rect(canvas, 19, 29, 34, 15, ink);
        rect(canvas, 23, 26, 26, 5, ink);
        rect(canvas, 21, 31, 30, 12, 0x633f45);
        rect(canvas, 25, 28, 22, 4, 0x633f45);
        for (int row = 0; row < 5; ++row) {
            int col = 30 - row * 6;
            int width = 12 + row * 12;
            rect(canvas, col, 5 + row * 4, width, 4, ink);
            rect(canvas, col + 2, 6 + row * 4, width - 4, 3, row % 2 ? 0xbc5362 : 0xd96d73);
        }
        rect(canvas, 4, 24, 64, 2, ink);
        rect(canvas, 32, 18, 8, 5, 0x6f354e);
        rect(canvas, 34, 19, 4, 3, 0xffc883);
        rect(canvas, 18, 41, 36, 3, 0x63b9ac);
    } else if (style == pet_home_box) {
        rect(canvas, 9, 24, 54, 5, 0xc38d5d);
        rect(canvas, 14, 22, 44, 15, ink);
        rect(canvas, 17, 25, 38, 14, 0x8a574c);
        rect(canvas, 20, 32, 32, 9, 0x8ec6b2);
        rect(canvas, 17, 34, 38, 7, 0x529990);
    } else if (style == pet_home_cushion) {
        rect(canvas, 9, 33, 54, 10, ink);
        rect(canvas, 13, 28, 46, 16, ink);
        rect(canvas, 15, 30, 42, 12, 0x77bdb5);
        rect(canvas, 11, 35, 50, 6, 0x77bdb5);
        rect(canvas, 15, 32, 42, 3, 0xa8dfc7);
        rect(canvas, 12, 39, 48, 4, 0x4d8a91);
        rect(canvas, 15, 40, 42, 2, 0x75afb0);
    }
    if (pose.sleeping && skin == pet_skin_ducks) {
        int breath = (pose.step % 3) == 1;
        rect(canvas, 20, 32, 32, 7, ink);
        rect(canvas, 23, 30 - breath, 17, 7 + breath, 0xffedce);
        rect(canvas, 29, 30, 10, 6, 0xffe091);
        rect(canvas, 37, 33, 5, 2, 0xe79052);
        rect(canvas, 34, 32, 2, 1, ink);
        for (int duckling = 0; duckling < duckling_count; ++duckling) {
            int col = 23 + duckling * 9;
            int row = 35 - duckling % 2;
            rect(canvas, col, row, 8, 4, 0xf5b954);
            rect(canvas, col + 2, row - 1, 4, 3, 0xffdc7b);
            rect(canvas, col + 4, row + 1, 2, 1, ink);
        }
    } else if (pose.sleeping) {
        int dog = skin == pet_skin_dog;
        const unsigned fur = dog ? 0xd89b60 : 0xffac63;
        const int breath = (pose.step % 3) == 1;
        rect(canvas, 20, 33, 32, 7, ink);
        rect(canvas, 23, 30 - breath, 18, 8 + breath, fur);
        rect(canvas, 24, 31 - breath, 14, 2, dog ? 0xedb878 : 0xffcd8d);
        rect(canvas, 40, 33, 10, 6, fur);
        if (dog) {
            rect(canvas, 37, 31, 5, 8, 0x875638);
        } else {
            rect(canvas, 39, 30, 3, 5, fur);
            rect(canvas, 47, 31, 3, 3, fur);
        }
        rect(canvas, 44, 35, 3, 1, ink);
        rect(canvas, 47, 37, 3, 2, 0xffecd3);
    }
    if (style == pet_home_box) {
        rect(canvas, 11, 37, 50, 7, ink);
        rect(canvas, 13, 38, 46, 5, 0xc79568);
        rect(canvas, 16, 37, 40, 2, 0xe7af75);
        rect(canvas, 34, 38, 4, 5, 0xf7cc91);
    }
    if (style == pet_home_cushion) {
        rect(canvas, 47, 41, 5, 4, 0xe8b777);
        rect(canvas, 48, 41, 3, 2, 0xffd891);
    }
    if (pose.sleeping) {
        for (int index = 0; index < 2; ++index) {
            int drift = (pose.step + index * 3) % 6;
            int col = 54 + drift * 2;
            int row = 23 - drift * 3;
            unsigned color = drift > 3 ? 0x79bbb9 : 0xb0efe0;
            rect(canvas, col, row, 5, 1, color);
            rect(canvas, col + 2, row + 1, 2, 2, color);
            rect(canvas, col, row + 3, 5, 1, color);
        }
    }
}

static void duck_pixel(void *canvas, PetRect rect, int left, int col, int row, int width, int height, unsigned color) {
    rect(canvas, left ? pet_width - col - width : col, row, width, height, color);
}

static void paint_ducks(void *canvas, PetRect rect, PetPose pose) {
    const unsigned ink = 0x55374a, beak = 0xef9357;
    const unsigned cream = 0xffecd0, yellow = 0xffd66d;
    int motion = pose.reaction || pose.envelope ? duck_waddle : pose.duck_action;
    int peck = motion == duck_peck && (pose.duck_frame == 2 || pose.duck_frame == 3
        || pose.duck_frame == 6 || pose.duck_frame == 7);
    int flap = (motion == duck_flap && pose.duck_frame >= 2 && pose.duck_frame <= 7) || pose.reaction;
    int head = peck ? 31 : 15 + pose.step;
    int head_col = peck ? 60 : 56;
    int left = pose.left;

    duck_pixel(canvas, rect, left, 46, 39, 6, 3 + pose.step, beak);
    duck_pixel(canvas, rect, left, 56, 39, 6, 4 - pose.step, beak);
    duck_pixel(canvas, rect, left, 41, 29, 22, 10, ink);
    duck_pixel(canvas, rect, left, 44, 27, 21, 14, ink);
    duck_pixel(canvas, rect, left, 43, 30, 18, 6, cream);
    duck_pixel(canvas, rect, left, 46, 29, 17, 10, cream);
    duck_pixel(canvas, rect, left, 47, flap ? 24 - pose.step * 2 : 32, 10, 4, 0xf5c27e);
    if (!peck) {
        duck_pixel(canvas, rect, left, 55, head + 8, 10, 14, ink);
        duck_pixel(canvas, rect, left, 57, head + 8, 6, 13, cream);
    }
    duck_pixel(canvas, rect, left, head_col, head, 10, 12, ink);
    duck_pixel(canvas, rect, left, head_col + 2, head - 2, 6, 2, ink);
    duck_pixel(canvas, rect, left, head_col + 2, head, 7, 10, cream);
    duck_pixel(canvas, rect, left, head_col + 6, head + 3, 2, pose.reaction ? 1 : 2, ink);
    duck_pixel(canvas, rect, left, head_col + 8, head + 6, peck ? 4 : 5, 3, beak);

    for (int duckling = 0; duckling < duckling_count; ++duckling) {
        int frame = pose.duck_frame;
        int catching = motion == duck_catch_up && pose.duck_actor == duckling;
        int lag = !catching ? 0 : frame <= 4 ? frame : (9 - frame) * 4 / 5;
        int hop = catching && frame >= 5 && frame <= 8 ? 2 + (frame % 2) * 2 : 0;
        if (pose.reaction) hop = (pose.reaction + duckling) % 3;
        int col = 4 + duckling * 13 - lag;
        int row = 30 + (pose.step + duckling) % 2 - hop;
        duck_pixel(canvas, rect, left, col + 2 + (pose.step + duckling) % 2, row + 9, 5, 2, beak);
        duck_pixel(canvas, rect, left, col, row + 3, 9, 6, ink);
        duck_pixel(canvas, rect, left, col + 1, row + 4, 7, 4, yellow);
        duck_pixel(canvas, rect, left, col + 5, row, 6, 7, ink);
        duck_pixel(canvas, rect, left, col + 6, row + 1, 4, 5, yellow);
        duck_pixel(canvas, rect, left, col + 8, row + 2, 1, 1, ink);
        duck_pixel(canvas, rect, left, col + 10, row + 4, 2, 2, beak);
    }

    if (pose.reaction >= 2 && pose.reaction <= 6) {
        duck_pixel(canvas, rect, left, 48, 13 - pose.reaction, 2, 8, 0xffd990);
        duck_pixel(canvas, rect, left, 45, 16 - pose.reaction, 8, 2, 0xffd990);
    }
    if (pose.envelope) {
        duck_pixel(canvas, rect, left, 54, 29, 17, 11, ink);
        duck_pixel(canvas, rect, left, 56, 30, 13, 8, cream);
        duck_pixel(canvas, rect, left, 56, 31, 4, 2, 0xc89968);
        duck_pixel(canvas, rect, left, 65, 31, 4, 2, 0xc89968);
        duck_pixel(canvas, rect, left, 60, 33, 5, 2, 0xc89968);
    }
}

static void paint_pet(void *canvas, PetRect rect, PetPose pose, int skin) {
    if (skin == pet_skin_ducks) {
        paint_ducks(canvas, rect, pose);
        return;
    }
    int dog = skin == pet_skin_dog;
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
            int swing = pose.reaction ? (pose.step ? 2 : 0) : (pose.step ? 2 : 1);
            int row = 6 - segment*swing/2;
            rect(canvas, (pose.left ? 20-col : col)*3, 3+row*3, 6, 5, ink);
            rect(canvas, (pose.left ? 20-col : col)*3+1, 4+row*3, 4, 3, fur);
        }
    }
    for (int row = 0; row < 11; ++row) {
        for (int col = 0; body[row][col]; ++col) {
            char cell = body[row][col];
            if (cell == ' ') continue;
            unsigned color = cell == '#' ? ink : cell == 'w' ? paper : cell == 't' ? 0x42cfbc : cell == 'O' ? (dog ? 0x875638 : 0xc16d44) : fur;
            int nod = pose.reaction && col >= 11 && row <= 5 ? (pose.reaction <= 4 ? 2 : 1) : 0;
            rect(canvas, (pose.left ? 21-col : col)*3, 3+row*3+nod, 3, 3, color);
        }
    }
    for (int leg = 0; leg < 2; ++leg) {
        int high = !pose.reaction && pose.step == leg;
        int foot = 5 + leg*7 + high;
        rect(canvas, (pose.left ? 20-foot : foot)*3, 35, 6, high ? 5 : 8, ink);
    }
    if (pose.reaction) {
        int brow = pose.left ? 12 : 49;
        int blink = !dog && pose.reaction <= 5;
        rect(canvas, brow, dog ? 17 : 16, blink ? 5 : 3, blink ? 1 : 2, ink);
        if (pose.reaction >= 2 && pose.reaction <= 6) {
            int sparkle_col = pose.left ? 44 : 24;
            int sparkle_row = 8 - pose.reaction;
            rect(canvas, sparkle_col, sparkle_row, 2, 8, 0xffd990);
            rect(canvas, sparkle_col-3, sparkle_row+3, 8, 2, 0xffd990);
        }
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

static void (*pet_todo_handler)(void);

#ifndef _WIN32
void ery_pet_set_todo_handler(void (*handler)(void)) {
    pet_todo_handler = handler;
}
#endif

static void paint_sprite_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    uint32_t *pixels = canvas;
    for (int pixel_row = row; pixel_row < row + height; ++pixel_row) {
        for (int pixel_col = col; pixel_col < col + width; ++pixel_col)
            pixels[pixel_row * pet_width + pixel_col] = 0xff000000u | color;
    }
}

void ery_pet_todo_sprite(uint32_t *pixels, int skin, int reaction) {
    paint_pet(pixels, paint_sprite_pixel, (PetPose){.step = reaction % 2, .reaction = reaction}, skin);
}

void ery_pet_home_sprite(uint32_t *pixels, int home, int skin) {
    paint_home(pixels, paint_sprite_pixel, home, (PetPose){.sleeping = 1, .step = 2}, skin);
}

typedef struct { int col, row, hit; } PetHit;

static void hit_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    PetHit *point = canvas;
    if (point->col >= col && point->col < col + width && point->row >= row && point->row < row + height)
        point->hit = 1;
}

static int pet_hit(PetPose pose, int skin, int col, int row) {
    if (!pose.visible || pose.sleeping || pose.envelope || pose.reaction
        || col < 0 || col >= pet_width || row < 0 || row >= pet_height) return 0;
    PetHit point = {col, row, 0};
    paint_pet(&point, hit_pixel, pose, skin);
    return point.hit;
}
