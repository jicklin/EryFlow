#include <stdint.h>

enum { pet_width = 72, pet_height = 48, walk_ms = 12000, delivery_ms = 1300 };
enum { roaming, carrying_out, carrying_in, returning };
typedef struct { double position; int visible, left, envelope, step; } PetPose;
typedef struct { int slot, count, mode; uint64_t anchor, elapsed, change; } PetScene;

static void set_scene(PetScene *scene, int slot, int count, uint64_t elapsed, int mode, uint64_t now) {
    if (mode != scene->mode) scene->change = now;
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
        uint64_t clock = scene.elapsed + (now - scene.anchor);
        int segment = (int)((clock / walk_ms) % (2 * scene.count));
        pose.left = segment >= scene.count;
        pose.visible = (pose.left ? 2 * scene.count - 1 - segment : segment) == scene.slot;
        double progress = (double)(clock % walk_ms) / walk_ms;
        pose.position = pose.left ? 1.0 - progress : progress;
    }
    pose.step = (int)((now / 160) % 2);
    return pose;
}

typedef void (*PetRect)(void *, int, int, int, int, unsigned);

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
