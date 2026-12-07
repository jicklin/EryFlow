#include <assert.h>
#if defined(_WIN32) && defined(ERY_PET_NATIVE_SMOKE)
#define WIN32_LEAN_AND_MEAN
#include <windows.h>

static LONG overlay_failures;

static BOOL WINAPI test_layered_attributes(HWND window, COLORREF key, BYTE alpha, DWORD flags) {
    if (InterlockedExchange(&overlay_failures, 0)) return FALSE;
    return SetLayeredWindowAttributes(window, key, alpha, flags);
}

#define SetLayeredWindowAttributes test_layered_attributes
#include "../native/pet_windows.c"
#undef SetLayeredWindowAttributes

typedef struct { HWND except, found; } OverlaySearch;

static BOOL CALLBACK find_overlay(HWND window, LPARAM data) {
    OverlaySearch *search = (OverlaySearch *)data;
    wchar_t name[32];
    if (window != search->except && GetClassNameW(window, name, 32) && !lstrcmpW(name, cat_class)
        && IsWindowVisible(window)) {
        search->found = window;
        return FALSE;
    }
    return TRUE;
}

static HWND wait_for_overlay(HWND except, DWORD timeout_ms) {
    uint64_t deadline = GetTickCount64() + timeout_ms;
    do {
        OverlaySearch search = {except, NULL};
        EnumThreadWindows(GetThreadId(pet_thread), find_overlay, (LPARAM)&search);
        if (search.found) return search.found;
        Sleep(10);
    } while (GetTickCount64() < deadline);
    return NULL;
}

static void wait_for_visibility(HWND window, int visible, DWORD timeout_ms) {
    uint64_t deadline = GetTickCount64() + timeout_ms;
    while (!!IsWindowVisible(window) != visible && GetTickCount64() < deadline) Sleep(10);
    assert(IsWindow(window) && !!IsWindowVisible(window) == visible);
}

static void check_minimized_cross_screen(void) {
    HWND root = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, L"STATIC", L"EryFlow Pet Test",
        WS_OVERLAPPEDWINDOW | WS_MINIMIZE, 0, 0, 200, 100, NULL, NULL, GetModuleHandleW(NULL), NULL);
    assert(root && IsIconic(root));

    InterlockedExchange(&overlay_failures, 1);
    assert(ery_pet_update(0, 2, 500, roaming, pet_skin_dog, pet_home_none, 78, 0));
    HWND walker = wait_for_overlay(NULL, 3000);
    assert(walker && GetWindowThreadProcessId(walker, NULL) != GetCurrentThreadId());
    RECT before, after;
    assert(GetWindowRect(walker, &before));
    Sleep(200);
    assert(GetWindowRect(walker, &after) && after.left > before.left && IsIconic(root));

    ery_pet_update(0, 2, 9000, roaming, pet_skin_dog, pet_home_kennel, 78, 0);
    HWND kennel = wait_for_overlay(walker, 1000);
    assert(kennel);
    wait_for_visibility(walker, 0, 500);
    wait_for_visibility(walker, 1, 2000);
    wait_for_visibility(walker, 0, 3000);
    assert(IsIconic(root) && IsWindowVisible(kennel));

    ShowWindow(root, SW_RESTORE);
    Sleep(200);
    assert(!IsWindowVisible(walker));

    ery_pet_shutdown();
    assert(!IsWindow(walker) && !IsWindow(kennel));
    DestroyWindow(root);
}
#else
#include "../native/pet_scene.h"
#include "../native/pet_theater.h"
#endif

static void check_stage_rect(void *canvas, int col, int row, int width, int height, unsigned color) {
    assert(col >= 0 && row >= 0 && width > 0 && height > 0);
    assert(col + width <= theater_width && row + height <= theater_height);
    uint64_t *signature = canvas;
    *signature = *signature * 31 + color + (unsigned)(col + 3 * row + 5 * width + 7 * height);
}

static void check_theater(void) {
    for (int story = theater_vending; story <= theater_desk; ++story) {
        for (int dog = 0; dog <= 1; ++dog) {
            uint64_t signatures[3] = {0};
            for (int role = theater_solo; role <= theater_guest; ++role) {
                PetTheater stage = {story, role, dog, 300, 0};
                assert(theater_live(stage, 300));
                assert(theater_live(stage, 300 + theater_ms - 1));
                assert(!theater_live(stage, 300 + theater_ms));
                for (uint64_t age = 0; age < theater_ms; age += theater_tick_ms) {
                    paint_theater(&signatures[role], check_stage_rect, stage, stage.started + age);
                }
            }
            assert(signatures[theater_solo] != signatures[theater_lead]);
            assert(signatures[theater_lead] != signatures[theater_guest]);
        }
    }
}

static void check_movers(void) {
    for (int furniture = theater_sofa; furniture <= theater_lamp; ++furniture) {
        uint64_t signatures[2] = {0};
        for (int left = 0; left <= 1; ++left) {
            PetTheater lead = {furniture, theater_lead, 1, 300, left};
            PetTheater guest = {furniture, theater_guest, 1, 300, left};
            for (uint64_t age = 0; age <= theater_ms; age += 20) {
                uint64_t departure = 0, arrival = 0;
                paint_theater(&departure, check_stage_rect, lead, lead.started + age);
                paint_theater(&arrival, check_stage_rect, guest, guest.started + age);
                assert(!departure || !arrival);
                if (age < movers_cross_ms) assert(!arrival);
                if (age >= movers_cross_ms) assert(!departure);
                if (age == 4000) assert(departure);
                if (age == 8000 || age == 10000) assert(arrival);
                if (age == theater_ms) assert(!arrival);
                signatures[left] = signatures[left] * 31 + departure + arrival;
            }
        }
        assert(signatures[0] != signatures[1]);
    }
}

static void check_lounge(void) {
    assert(!lounge_visit_frame(lounge_sofa, lounge_visit_ms - 1));
    assert(!lounge_visit_frame(lounge_lamp | lounge_chair, lounge_visit_ms));
    assert(lounge_visit_frame(lounge_sofa, lounge_visit_ms) == 1);
    assert(lounge_visit_frame(lounge_sofa, lounge_period_ms + lounge_visit_ms) == 1);
    assert(!lounge_visit_frame(lounge_sofa, lounge_visit_ms + 2*lounge_walk_ms + lounge_sleep_ms));
    for (int left = 0; left <= 1; ++left) {
        uint64_t empty = 0, sofa = 0, room = 0;
        int full = lounge_sofa | lounge_chair | lounge_lamp;
        paint_lounge(&empty, check_stage_rect, 0, left, 0);
        paint_lounge(&sofa, check_stage_rect, lounge_sofa, left, 0);
        paint_lounge(&room, check_stage_rect, full, left, 0);
        assert(!empty && sofa && room != sofa);
        for (uint64_t elapsed = 0; elapsed < 2*lounge_walk_ms + lounge_sleep_ms; elapsed += lounge_tick_ms) {
            uint64_t visiting = 0;
            paint_lounge(&visiting, check_stage_rect, full, left,
                         lounge_visit_frame(full, lounge_visit_ms + elapsed));
            if (elapsed >= lounge_walk_ms && elapsed < lounge_walk_ms + lounge_sleep_ms)
                assert(visiting != room);
        }
    }
}

static void check_cinema(void) {
    assert(!cinema_film_time(cinema_launch_ms));
    assert(cinema_film_time(cinema_rewind_ms - 800) == cinema_film_time(cinema_rewind_ms + 800));
    assert(cinema_film_time(cinema_rewind_ms + 800) > cinema_film_time(cinema_rewind_ms + 1600));
    assert(!cinema_film_time(cinema_end_ms));
    uint64_t signatures[2] = {0};
    for (int left = 0; left <= 1; ++left) {
        PetTheater lead = {theater_cinema, theater_lead, 1, 300, left};
        PetTheater guest = {theater_cinema, theater_guest, 1, 300, left};
        for (uint64_t age = 0; age <= theater_ms; age += 20) {
            uint64_t projector = 0, film = 0;
            paint_theater(&projector, check_stage_rect, lead, lead.started + age);
            paint_theater(&film, check_stage_rect, guest, guest.started + age);
            assert((projector != 0) == (age < theater_ms));
            assert((film != 0) == (age >= cinema_light_ms && age < cinema_end_ms));
            signatures[left] = signatures[left] * 31 + projector + film;
        }
    }
    assert(signatures[0] != signatures[1]);
}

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
    assert(asleep.position == pet_home_position(first));
    assert(!same_home(asleep, pet_pose(first, 9000)));
    assert(!pet_pose(first, 10000).sleeping && pet_pose(first, 10000).position > pet_home_position(first));
    assert(!pet_pose(first, walk_ms).visible && pet_pose(second, walk_ms).visible);
    PetPose return_nap = pet_pose(second, 2 * walk_ms + 2600);
    assert(return_nap.visible && return_nap.sleeping && return_nap.left);
    assert(return_nap.position == pet_home_position(second));
    assert(!pet_pose(second, 3 * walk_ms).visible && pet_pose(first, 3 * walk_ms).visible);
    int blocks = 0;
    for (int style = pet_home_box; style <= pet_home_cushion; ++style) {
        for (int dog = 0; dog <= 1; ++dog) {
            for (int step = 0; step < 6; ++step) {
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

    int positions[] = {22, 50, 78};
    for (int index = 0; index < 3; ++index) {
        PetScene scene = {0};
        set_scene(&scene, 0, 2, 0, roaming, 0);
        scene.home = pet_home_cushion;
        scene.home_percent = positions[index];
        double position = positions[index] / 100.0;
        for (int left = 0; left <= 1; ++left) {
            uint64_t start = left ? 3 * walk_ms : 0;
            uint64_t arrival = start + (uint64_t)((left ? 1.0 - position : position) * (walk_ms - nap_ms));
            PetPose before = pet_pose(scene, arrival - 10);
            PetPose inside = pet_pose(scene, arrival + 10);
            PetPose after = pet_pose(scene, arrival + nap_ms + 10);
            assert(!before.sleeping && !after.sleeping);
            assert(inside.visible && inside.sleeping && inside.left == left && inside.position == position);
            assert(left ? before.position > position && after.position < position
                        : before.position < position && after.position > position);
            assert(!pet_pose(scene, left ? start - 1 : walk_ms).visible);
        }
    }
}

static void check_ducks(void) {
    PetScene ducks = {0};
    set_scene(&ducks, 0, 2, 0, roaming, 0);
    ducks.skin = pet_skin_ducks;
    PetScene cat = ducks;
    cat.skin = pet_skin_cat;
    unsigned actions = 0;
    int blocks = 0;
    for (uint64_t now = 0; now < 80 * walk_ms; now += 39) {
        PetPose next = pet_pose(ducks, now);
        PetPose baseline = pet_pose(cat, now);
        assert(next.position == baseline.position && next.visible == baseline.visible && next.left == baseline.left);
        if (!next.visible) assert(next.duck_action == duck_waddle);
        else {
            assert(next.duck_actor >= 0 && next.duck_actor < duckling_count);
            assert(next.duck_frame >= 0 && next.duck_frame < duck_action_frames);
            actions |= 1u << next.duck_action;
            paint_pet(&blocks, check_rect, next, pet_skin_ducks);
        }
    }
    assert(actions == 0x0fu && blocks > 0);

    PetPose walking = {.visible = 1};
    assert(pet_hit(walking, pet_skin_ducks, 60, 18));
    assert(pet_hit(walking, pet_skin_ducks, 9, 33));
    assert(!pet_hit(walking, pet_skin_ducks, 3, 10));
    walking.left = 1;
    assert(pet_hit(walking, pet_skin_ducks, 71 - 60, 18));
    assert(pet_hit(walking, pet_skin_ducks, 71 - 9, 33));
    for (int reaction = 0; reaction <= 8; ++reaction) {
        walking.reaction = reaction;
        walking.step = reaction % 2;
        walking.envelope = reaction % 2;
        paint_pet(&blocks, check_rect, walking, pet_skin_ducks);
    }
    for (int style = pet_home_box; style <= pet_home_cushion; ++style) {
        for (int frame = 0; frame < 6; ++frame)
            paint_home(&blocks, check_rect, style, (PetPose){.sleeping = 1, .step = frame}, pet_skin_ducks);
    }
    set_scene(&ducks, 0, 2, 5400, carrying_out, 5400);
    PetPose delivery = pet_pose(ducks, 5600);
    assert(delivery.envelope && delivery.duck_action == duck_waddle);
    assert(!pet_hit(delivery, pet_skin_ducks, 60, 18));
}

static void check_pat(void) {
    PetScene scene = {0};
    PetPat pat = {0};
    set_scene(&scene, 0, 2, 0, roaming, 0);
    PetPose walking = pet_pose(scene, 3000);
    assert(!pet_hit(walking, 1, 0, 0));
    assert(!pet_hit(walking, 1, pet_width, 27));
    assert(!pet_hit(walking, 1, 71, 47));
    assert(pet_hit(walking, 1, 45, 27));
    assert(pet_hit(walking, 0, 45, 27));
    PetPose left = walking;
    left.left = 1;
    assert(pet_hit(left, 1, 20, 27));

    assert(pet_pat(&pat, scene, walking, 3000));
    PetPose reaction = pat_pose(&pat, scene, 3150);
    assert(reaction.visible && reaction.reaction && reaction.position == walking.position);
    assert(!same_sprite(reaction, walking));
    assert(!pet_hit(reaction, 1, 45, 27));
    assert(!pet_pat(&pat, scene, walking, 3150));
    PetPose resuming = pat_pose(&pat, scene, 3750);
    assert(resuming.position > walking.position && resuming.position < pet_pose(scene, 3750).position);
    PetPose resumed = pat_pose(&pat, scene, 3000 + pat_ms);
    assert(!resumed.reaction && resumed.position == pet_pose(scene, 3000 + pat_ms).position);

    int blocks = 0;
    for (int frame = 1; frame <= pat_ms / pat_step_ms; ++frame) {
        reaction.reaction = frame;
        reaction.step = frame % 2;
        for (int dog = 0; dog <= 1; ++dog) {
            for (int facing_left = 0; facing_left <= 1; ++facing_left) {
                reaction.left = facing_left;
                paint_pet(&blocks, check_rect, reaction, dog);
            }
        }
    }
    assert(blocks > 100);

    assert(pet_pat(&pat, scene, pet_pose(scene, walk_ms - 50), walk_ms - 50));
    assert(!pat_pose(&pat, scene, walk_ms).visible && !pat.ends);
    assert(!pet_pat(&pat, scene, pet_pose(scene, walk_ms), walk_ms));
    set_scene(&scene, 0, 1, 8100, roaming, 8100);
    scene.home = pet_home_box;
    PetPose sleeping = pet_pose(scene, 8100);
    assert(sleeping.sleeping && !pet_can_pat(scene, sleeping, 8100));
    set_scene(&scene, 0, 1, 0, roaming, 20000);
    assert(pet_pat(&pat, scene, pet_pose(scene, 20000), 20000));
    set_scene(&scene, 0, 1, 100, carrying_out, 20100);
    PetPose sending = pat_pose(&pat, scene, 20100);
    assert(sending.envelope && !sending.reaction && !pat.ends);
    assert(!pet_can_pat(scene, sending, 20100));
    assert(!pet_hit(sending, 0, 45, 27));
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
#if defined(_WIN32) && defined(ERY_PET_NATIVE_SMOKE)
    check_minimized_cross_screen();
#endif
    check_clock_correction();
    check_home();
    check_ducks();
    check_pat();
    check_reminders();
    check_theater();
    check_movers();
    check_lounge();
    check_cinema();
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
