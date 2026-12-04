#include <assert.h>
#include "../native/pet_scene.h"

static void check_rect(void *canvas, int col, int row, int width, int height, unsigned color) {
    assert(col >= 0 && row >= 0 && col + width <= pet_width && row + height <= pet_height);
    ++*(int *)canvas;
}

static void check_clock_correction(void) {
    PetScene clock = {0};
    set_scene(&clock, 0, 2, 1000, roaming, 100);
    for (uint64_t now = 200; now <= 1400; now += 100) {
        uint64_t before = scene_clock(&clock, now);
        set_scene(&clock, 0, 2, now + 800, roaming, now);
        assert(scene_clock(&clock, now) == before);
        assert(scene_clock(&clock, now + 16) >= before + 14);
    }
    assert(scene_clock(&clock, 1800) == 2600);
    set_scene(&clock, 1, 2, 15000, roaming, 1800);
    assert(scene_clock(&clock, 1800) == 15000);
    assert(pet_pose(clock, 1800).visible);

    set_scene(&clock, 1, 2, 15180, roaming, 1900);
    assert(scene_clock(&clock, 1900) == 15100);
    assert(scene_clock(&clock, 2540) == 15820);
    PetPose first = pet_pose(clock, 2540);
    PetPose moved = first;
    moved.position += 0.01;
    assert(same_sprite(first, moved));
    moved.step = !first.step;
    assert(!same_sprite(first, moved));
}

static void check_home(void) {
    PetScene first = {0}, second = {0};
    set_scene(&first, 0, 2, 0, roaming, 0);
    set_scene(&second, 1, 2, 0, roaming, 0);
    first.home = pet_home_box;
    second.home = pet_home_kennel;
    assert(!pet_pose(first, 7000).sleeping);
    PetPose asleep = pet_pose(first, 8100);
    assert(asleep.visible && asleep.sleeping && !asleep.left);
    assert(asleep.position == pet_home_position);
    assert(!same_home(asleep, pet_pose(first, 9000)));
    assert(!pet_pose(first, 10000).sleeping && pet_pose(first, 10000).position > pet_home_position);
    assert(!pet_pose(first, walk_ms).visible && pet_pose(second, walk_ms).visible);
    PetPose return_nap = pet_pose(second, 2 * walk_ms + 2600);
    assert(return_nap.visible && return_nap.sleeping && return_nap.left);
    assert(return_nap.position == pet_home_position);
    assert(!pet_pose(second, 3 * walk_ms).visible && pet_pose(first, 3 * walk_ms).visible);
    int blocks = 0;
    for (int style = pet_home_box; style <= pet_home_kennel; ++style) {
        for (int dog = 0; dog <= 1; ++dog) {
            for (int step = 0; step < 3; ++step) {
                asleep.step = step;
                paint_home(&blocks, check_rect, style, asleep, dog);
            }
            paint_home(&blocks, check_rect, style, (PetPose){0}, dog);
        }
    }
    assert(blocks > 100);
    set_scene(&first, 0, 2, 8100, carrying_out, 8100);
    PetPose delivery = pet_pose(first, 8100);
    assert(delivery.visible && delivery.envelope && !delivery.sleeping);
}

static void check_reminders(void) {
    const uint64_t minute = 60000;
    PetReminders reminders = {0};
    assert(!tick_reminders(&reminders, 0));
    set_reminders(&reminders, 1, 2, 0);
    assert(!tick_reminders(&reminders, minute - 1));
    assert(tick_reminders(&reminders, minute) == pet_reminder_rest);
    set_reminders(&reminders, 1, 2, minute + 1000);
    assert(tick_reminders(&reminders, minute + 1000) == pet_reminder_rest);
    assert(!tick_reminders(&reminders, minute + pet_reminder_show_ms));
    assert(tick_reminders(&reminders, minute * 2) == (pet_reminder_rest | pet_reminder_water));

    set_reminders(&reminders, 0, 2, minute * 2 + 5000);
    assert(tick_reminders(&reminders, minute * 2 + 5000) == pet_reminder_water);
    assert(!tick_reminders(&reminders, minute * 3));
    assert(tick_reminders(&reminders, minute * 4) == pet_reminder_water);
    set_reminders(&reminders, 1, 2, minute * 4);
    assert(tick_reminders(&reminders, minute * 5) == pet_reminder_rest);
    set_reminders(&reminders, 2, 2, minute * 5 + 1000);
    assert(!tick_reminders(&reminders, minute * 5 + 1000));
    assert(tick_reminders(&reminders, minute * 6) == pet_reminder_water);

    assert(tick_reminders(&reminders, minute * 90) == (pet_reminder_rest | pet_reminder_water));
    assert(!tick_reminders(&reminders, minute * 90 + pet_reminder_show_ms));
    assert(!tick_reminders(&reminders, minute * 91));
    assert(tick_reminders(&reminders, minute * 92) == (pet_reminder_rest | pet_reminder_water));
}

int main(void) {
    check_clock_correction();
    check_home();
    check_reminders();
    PetScene first = {0}, second = {0};
    set_scene(&first, 0, 2, 0, roaming, 0);
    set_scene(&second, 1, 2, 0, roaming, 0);
    for (uint64_t time = 0; time < 4 * walk_ms; time += 73) {
        PetPose here = pet_pose(first, time), there = pet_pose(second, time);
        assert(here.visible != there.visible);
        assert(here.position >= 0 && here.position <= 1);
    }
    assert(pet_pose(second, walk_ms).visible && pet_pose(second, 2 * walk_ms).left);
    set_scene(&first, 0, 2, 0, carrying_out, 100);
    assert(pet_pose(first, 200).envelope && !pet_pose(first, 1500).visible);
    set_scene(&second, 1, 2, 0, carrying_in, 100);
    assert(pet_pose(second, 1500).envelope && pet_pose(second, 1500).visible);
    set_scene(&first, 0, 2, 0, returning, 1500);
    assert(pet_pose(first, 1600).left && !pet_pose(first, 1600).envelope);
    int blocks = 0;
    for (int dog = 0; dog <= 1; ++dog) {
        paint_pet(&blocks, check_rect, pet_pose(first, 1600), dog);
        paint_pet(&blocks, check_rect, pet_pose(second, 1600), dog);
    }
    assert(blocks > 100);
    return 0;
}
