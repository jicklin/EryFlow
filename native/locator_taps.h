#include <stdint.h>

static uint64_t press_time, previous_release;
static int pressing, clean, waiting;

static void reset_taps(void) {
    pressing = clean = waiting = 0;
}

static void cancel_taps(void) {
    clean = waiting = 0;
}

static int ctrl_transition(int down, uint64_t now) {
    if (down) {
        if (!pressing) {
            pressing = clean = 1;
            press_time = now;
        }
        return 0;
    }
    if (!pressing) return 0;
    pressing = 0;
    if (!clean || now - press_time > 300) {
        waiting = 0;
        return 0;
    }
    if (waiting && now - previous_release <= 450) {
        waiting = 0;
        return 1;
    }
    previous_release = now;
    waiting = 1;
    return 0;
}
