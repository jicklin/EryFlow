#include <assert.h>
#include "../native/locator_taps.h"

int main(void) {
    reset_taps();
    assert(!ctrl_transition(1, 100));
    assert(!ctrl_transition(0, 150));
    assert(!ctrl_transition(1, 250));
    assert(ctrl_transition(0, 300));
    assert(!ctrl_transition(1, 400));
    cancel_taps();
    assert(!ctrl_transition(0, 450));
    assert(!ctrl_transition(1, 500));
    assert(!ctrl_transition(0, 550));
    assert(!ctrl_transition(1, 600));
    assert(!ctrl_transition(0, 910));
    assert(!ctrl_transition(1, 950));
    assert(!ctrl_transition(0, 990));
    assert(!ctrl_transition(1, 1500));
    assert(!ctrl_transition(0, 1550));
    return 0;
}
