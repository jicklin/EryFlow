#include <assert.h>
#include "../native/pet_scene.h"

static void check_rect(void *canvas, int col, int row, int width, int height, unsigned color) {
    assert(col >= 0 && row >= 0 && col + width <= pet_width && row + height <= pet_height);
    ++*(int *)canvas;
}

int main(void) {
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
