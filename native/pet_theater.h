enum { theater_width = 244, theater_height = 100, theater_ms = 11800, theater_tick_ms = 33 };
enum { theater_vending, theater_fishing, theater_desk, theater_sofa, theater_chair, theater_lamp, theater_cinema };
enum { theater_solo, theater_lead, theater_guest };
enum { movers_cross_ms = 6400 };
enum { lounge_sofa = 1, lounge_chair = 2, lounge_lamp = 4 };
enum { lounge_period_ms = 120000, lounge_visit_ms = 25000, lounge_walk_ms = 1400,
       lounge_sleep_ms = 5400, lounge_tick_ms = 100 };

typedef struct { int story, role, dog; uint64_t started; int left; } PetTheater;
typedef struct { void *canvas; PetRect rect; int col, row, mirror; } TheaterCanvas;

static int theater_is_moving(int story) {
    return story >= theater_sofa && story <= theater_lamp;
}

static int theater_at_edge(int story) {
    return theater_is_moving(story) || story == theater_cinema;
}

static int theater_position(uint64_t age, uint64_t start, uint64_t end, int from, int to) {
    if (age <= start) return from;
    if (age >= end) return to;
    return from + (int)((int64_t)(age - start) * (to - from) / (int64_t)(end - start));
}

static void theater_block(void *canvas, int col, int row, int width, int height, unsigned color) {
    TheaterCanvas *stage = canvas;
    int left = col + stage->col, top = row + stage->row;
    int right = left + width, bottom = top + height;
    if (left < 0) left = 0;
    if (top < 0) top = 0;
    if (right > theater_width) right = theater_width;
    if (bottom > theater_height) bottom = theater_height;
    if (left < right && top < bottom)
        stage->rect(stage->canvas, stage->mirror ? theater_width - right : left,
                    top, right - left, bottom - top, color);
}

static void theater_pet(TheaterCanvas *stage, int col, int row, int dog, int left, int step, int reaction) {
    TheaterCanvas actor = *stage;
    actor.col = col;
    actor.row = row;
    paint_pet(&actor, theater_block, (PetPose){.left = left, .step = step, .reaction = reaction}, dog);
}

static void theater_spark(TheaterCanvas *stage, int col, int row, unsigned color) {
    theater_block(stage, col + 3, row, 2, 8, color);
    theater_block(stage, col, row + 3, 8, 2, color);
}

static void theater_bone(TheaterCanvas *stage, int col, int row, int length) {
    theater_block(stage, col + 6, row + 5, length - 12, 8, 0xf4c789);
    theater_block(stage, col + 6, row + 5, length - 12, 4, 0xffe6b7);
    for (int end = 0; end < 2; ++end) {
        int knob = col + (end ? length - 12 : 0);
        theater_block(stage, knob + 2, row, 8, 18, 0xffe6b7);
        theater_block(stage, knob, row + 2, 12, 5, 0xffe6b7);
        theater_block(stage, knob, row + 11, 12, 5, 0xf4c789);
    }
}

static void theater_vending_scene(TheaterCanvas *stage, uint64_t age, int right) {
    if (!right) {
        theater_block(stage, 182, 14, 46, 70, 0x9f5a78);
        theater_block(stage, 186, 18, 38, 62, 0xdb7796);
        theater_block(stage, 190, 22, 30, 31, 0x2d465d);
        theater_bone(stage, 193, 28, 24);
        theater_block(stage, 199, 57, 20, 3, 0x56394e);
        theater_block(stage, 190, 67, 29, 11, 0x432e45);
        if (age >= 1400 && age < 2700) {
            int coin = theater_position(age, 1400, 2700, 92, 200);
            int height = coin < 146 ? coin - 92 : 200 - coin;
            theater_block(stage, coin, 60 - height / 2, 7, 7, 0xffda71);
        }
        if (age >= 2700 && age < 4700) {
            int rise = (int)((age - 2700) % 500) / 125;
            theater_spark(stage, 204, 7 - rise, 0xffda71);
        }
        int actor = theater_position(age, 0, 1500, 4, 102);
        actor = theater_position(age, 4300, 5450, actor, 179);
        theater_pet(stage, actor, 40, 1, 0, (int)(age / 135 % 2), age > 2700 && age < 4350 ? 2 : 0);
        if (age >= 4250) theater_bone(stage, theater_position(age, 4250, 5550, 150, 244), 66, 94);
        if (age > 8800) {
            theater_spark(stage, 220, 29, 0xffd87c);
            theater_spark(stage, 232, 41, 0xffd87c);
        }
    } else {
        theater_block(stage, 146, 73, 50, 10, 0x5a639d);
        theater_block(stage, 152, 76, 38, 4, 0x9a9ad1);
        if (age >= 5400) {
            int col = theater_position(age, 5400, 7100, -94, 16);
            if (age > 7100 && age < 8300) col -= (int)((age - 7100) / 180 % 2) * 7;
            if (age >= 8300) col = theater_position(age, 8300, 9250, 16, 100);
            int row = age < 9050 ? 66 : theater_position(age, 9050, 9250, 66, 70);
            theater_bone(stage, col, row, 94);
            if (age > 6600) {
                int dog = age < 8300 ? 1 : 1 + theater_position(age, 8300, 9250, 0, 37);
                theater_pet(stage, dog, 40, 1, age > 7250 && age < 8300, (int)(age / 135 % 2), 0);
            }
        }
        theater_pet(stage, 170, 40, 0, 1, 0, age > 9250 ? 2 + (int)(age / 180 % 4) : 0);
        if (age > 9250) theater_spark(stage, 147, 29, 0xffd87c);
    }
}

static void theater_fishing_scene(TheaterCanvas *stage, uint64_t age, int right) {
    if (!right) {
        int lift = theater_position(age, 7600, 9250, 0, 32);
        theater_pet(stage, 103, 41, 1, 0, 0, age > 9250 ? 4 : 0);
        for (int segment = 0; segment < 10; ++segment) {
            theater_block(stage, 157 + segment * 6, 53 - segment * (3 + lift / 11), 8, 4, 0xc5966d);
        }
        if (age > 1100) theater_block(stage, 215, 30 - lift / 2, 29, 1, 0xb0d4d6);
        if (age > 9250) {
            theater_block(stage, 210, 41, 12, 18, 0xe5a9c2);
            theater_block(stage, 203, 54, 15, 7, 0xe5a9c2);
            theater_block(stage, 210, 41, 12, 4, 0xaa6c9c);
            theater_spark(stage, 222, 24, 0xd8ecff);
        }
    } else {
        theater_block(stage, 0, 71, 244, 13, 0x407e9e);
        theater_block(stage, 0, 81, 244, 3, 0x335d82);
        for (int ripple = 0; ripple < 6; ++ripple) {
            int col = 7 + 37 * ripple + (int)(age / 310 % 6);
            theater_block(stage, col, 75 + 3 * (ripple % 2), 12 + ripple, 1, 0x72b1c1);
        }
        if (age < 9250) {
            int col = age < 7600 ? 87 : theater_position(age, 7600, 9250, 87, -12);
            int row = age < 7600 ? 65 + (int)(age / 240 % 3) : theater_position(age, 7600, 9250, 65, 22);
            theater_block(stage, 0, 30, col, 1, 0xb0d4d6);
            theater_block(stage, col, 30, 1, row - 30, 0xb0d4d6);
            if (age > 7600) {
                theater_block(stage, col + 2, row, 12, 18, 0xe5a9c2);
                theater_block(stage, col - 5, row + 12, 15, 7, 0xe5a9c2);
            } else {
                theater_block(stage, col - 5, row, 10, 8, 0xfa889a);
                theater_block(stage, col - 5, row + 5, 10, 3, 0xffd7c3);
            }
        }
        theater_pet(stage, 160, 34, 0, 1, 0, age > 7700 && age < 8700 ? 4 : 0);
    }
}

static void theater_desk_scene(TheaterCanvas *stage, uint64_t age, int right, int dog) {
    int desk = right ? 49 : 151;
    theater_block(stage, desk, 55, 78, 5, 0xcb9275);
    theater_block(stage, desk + 3, 60, 5, 23, 0xa66e64);
    theater_block(stage, desk + 69, 60, 5, 23, 0xa66e64);
    theater_block(stage, desk + 24, 28, 35, 19, 0x5a6992);
    theater_block(stage, desk + 27, 31, 29, 13, age > 7650 ? 0x272d4a : 0x82c9bc);
    theater_block(stage, desk + 39, 47, 5, 8, 0x5a6992);
    if (!right) {
        int col = theater_position(age, 0, 2300, 0, 82);
        theater_pet(stage, col, 40, dog, 0, age < 2300 ? (int)(age / 140 % 2) : 0, age > 3200 ? 3 : 0);
        if (age > 2200) {
            theater_block(stage, 103, 23, 39, 13, 0x637ca2);
            theater_block(stage, 112, 29, 21, 2, 0xd8ebf9);
            theater_block(stage, 117, 33, 11, 1, 0xd8ebf9);
        }
    } else if (age > 7300) {
        TheaterCanvas bed = *stage;
        bed.col = 112;
        bed.row = 36;
        paint_home(&bed, theater_block, pet_home_box, (PetPose){.sleeping = 1, .step = (int)(age / 500 % 3)}, dog);
        theater_block(stage, 82, 34, 4, 8, 0xd8ebf9);
        theater_block(stage, 91, 34, 4, 8, 0xd8ebf9);
    } else {
        theater_pet(stage, theater_position(age, 5200, 7000, -pet_width, 112), 40, dog, 0, (int)(age / 150 % 2), 0);
    }
}

static int theater_live(PetTheater theater, uint64_t now) {
    return now - theater.started < theater_ms;
}

static void paint_furniture(TheaterCanvas *stage, int story, int col, int row, int narrow) {
    if (story == theater_sofa) {
        int width = narrow ? 49 : 106;
        theater_block(stage, col+9, row, width-18, 26, 0x6a3e65);
        theater_block(stage, col+12, row+3, width-24, 18, 0xbb759c);
        if (!narrow) theater_block(stage, col+51, row+5, 3, 14, 0x9c5a83);
        theater_block(stage, col, row+14, width, 18, 0x6a3e65);
        theater_block(stage, col+3, row+16, width-6, 7, 0xd798b4);
        theater_block(stage, col+4, row+23, width-8, 6, 0x9c5a83);
        theater_block(stage, col+7, row+32, 6, 5, 0x67484f);
        theater_block(stage, col+width-13, row+32, 6, 5, 0x67484f);
    } else if (story == theater_chair) {
        theater_block(stage, col+5, row, 10, 30, 0xbd8260);
        theater_block(stage, col+8, row+4, 4, 18, 0xf8be85);
        theater_block(stage, col+5, row+23, 36, 7, 0xf8be85);
        theater_block(stage, col+8, row+30, 5, 12, 0xbd8260);
        theater_block(stage, col+33, row+30, 5, 12, 0xbd8260);
    } else {
        theater_block(stage, col+22, row+13, 5, 29, 0xc29268);
        theater_block(stage, col+13, row+41, 23, 5, 0xc29268);
        theater_block(stage, col+13, row, 23, 5, 0xf8da8e);
        theater_block(stage, col+10, row+5, 29, 7, 0xf8da8e);
        theater_block(stage, col+7, row+12, 35, 6, 0xe6ad66);
    }
}

static void paint_resting_mover(TheaterCanvas *stage, int col, int row, int left, int dark) {
    unsigned fur = dark ? 0xba7b57 : 0xe2a36c;
    theater_block(stage, col+3, row+3, 35, 13, 0x473142);
    theater_block(stage, col+5, row+5, 31, 8, fur);
    int head = left ? col : col+28;
    theater_block(stage, head, row+1, 16, 13, 0x473142);
    theater_block(stage, head+2, row+3, 12, 8, fur);
    theater_block(stage, head+(left ? 10 : 3), row, 5, 9, 0x875638);
    theater_block(stage, head+(left ? 3 : 10), row+8, 3, 1, 0x473142);
}

static void paint_room_furniture(TheaterCanvas *stage, int story) {
    if (story == theater_sofa) paint_furniture(stage, story, 72, 49, 0);
    else if (story == theater_chair) paint_furniture(stage, story, 19, 44, 0);
    else if (story == theater_lamp) paint_furniture(stage, story, 176, 40, 0);
}

static int lounge_visit_frame(int stock, uint64_t age) {
    uint64_t phase = age % lounge_period_ms;
    if (!(stock & lounge_sofa) || phase < lounge_visit_ms
        || phase >= lounge_visit_ms + 2*lounge_walk_ms + lounge_sleep_ms) return 0;
    return 1 + (int)((phase - lounge_visit_ms) / lounge_tick_ms);
}

static void paint_lounge(void *canvas, PetRect rect, int stock, int left, int visit) {
    if (!stock) return;
    TheaterCanvas stage = {canvas, rect, 0, 0, left};
    theater_block(&stage, 17, 86, 202, 3, 0x554863);
    theater_block(&stage, 26, 89, 184, 3, 0x685674);
    if (stock & lounge_lamp) paint_room_furniture(&stage, theater_lamp);
    if (stock & lounge_chair) paint_room_furniture(&stage, theater_chair);
    if (stock & lounge_sofa) paint_room_furniture(&stage, theater_sofa);
    if (visit && (stock & lounge_sofa)) {
        uint64_t age = (uint64_t)(visit - 1) * lounge_tick_ms;
        if (age < lounge_walk_ms) {
            int col = theater_position(age, 0, lounge_walk_ms, -pet_width, 76);
            int row = theater_position(age, 1050, lounge_walk_ms, 43, 28);
            theater_pet(&stage, col, row, 1, 0, visit / 2 % 2, 0);
        } else if (age < lounge_walk_ms + lounge_sleep_ms) {
            int nap = 1 + (int)((age - lounge_walk_ms) / 500 % 3);
            paint_resting_mover(&stage, 96, 55, 1, 0);
            int col = 93 - nap * 4;
            int row = 49 - nap * 5;
            theater_block(&stage, col, row, 7, 1, 0xf8da8e);
            theater_block(&stage, col + 3, row + 1, 1, 2, 0xf8da8e);
            theater_block(&stage, col, row + 3, 7, 1, 0xf8da8e);
        } else {
            uint64_t step = age - lounge_walk_ms - lounge_sleep_ms;
            int col = theater_position(step, 0, lounge_walk_ms, 76, -pet_width);
            int row = theater_position(step, 0, 350, 28, 43);
            theater_pet(&stage, col, row, 1, 1, visit / 2 % 2, 0);
        }
    }
}

static void paint_movers(TheaterCanvas *stage, PetTheater theater, uint64_t age) {
    int guest = theater.role == theater_guest;
    int sofa = theater.story == theater_sofa;
    if (guest && age < movers_cross_ms) return;
    if (guest && age >= 9400) {
        paint_room_furniture(stage, theater.story);
        if (sofa) {
            paint_resting_mover(stage, 81, 55, 1, 0);
            paint_resting_mover(stage, 125, 56, 0, 1);
        } else {
            paint_resting_mover(stage, 51, 70, 1, 0);
            paint_resting_mover(stage, 148, 70, 0, 1);
        }
        int drift = (int)((age-9400)/240 % 4);
        theater_spark(stage, 164+drift*4, 48-drift*5, 0xffde99);
        return;
    }
    if (!guest && age >= movers_cross_ms) return;

    int group;
    int reverse = 0;
    int narrow = sofa && (guest || age >= 4150);
    if (guest) {
        int destination = sofa ? 43 : theater.story == theater_chair ? -10 : 147;
        group = theater_position(age, movers_cross_ms, 9050, -158, destination);
    } else if (sofa && age < 4150) {
        group = theater_position(age, 0, 2300, -150, 108);
        if (age >= 2300 && age < 3150) {
            group = 108 - (int)((age-2300)/110 % 2)*5;
            theater_spark(stage, 235, 17, 0xf9c879);
        } else if (age >= 3150) {
            group = theater_position(age, 3150, 4150, 108, 70);
            reverse = 1;
        }
    } else if (sofa) {
        group = theater_position(age, 4520, movers_cross_ms, 70, theater_width);
    } else {
        group = theater_position(age, 0, movers_cross_ms, -150, theater_width);
    }
    int step = (int)(age/120 % 2);
    int front = sofa && !narrow ? 112 : 86;
    theater_pet(stage, group, 42, 1, reverse, step, 0);
    theater_pet(stage, group+front, 42, 1, reverse, !step, 0);
    int furniture_row = 22+step*2;
    if (guest && age >= 9050) {
        int floor_row = sofa ? 49 : theater.story == theater_chair ? 44 : 40;
        furniture_row = theater_position(age, 9050, 9400, 23, floor_row);
    }
    paint_furniture(stage, theater.story, group+29, furniture_row, narrow);
}

enum { cinema_light_ms = 1800, cinema_launch_ms = 3000, cinema_rewind_ms = 6200, cinema_end_ms = 10400 };

static unsigned cinema_film_time(uint64_t age) {
    if (age <= cinema_launch_ms) return 0;
    if (age <= cinema_rewind_ms) return (unsigned)(age - cinema_launch_ms);
    uint64_t rewind = age - cinema_rewind_ms;
    unsigned length = cinema_rewind_ms - cinema_launch_ms;
    return rewind >= length ? 0 : length - (unsigned)rewind;
}

static void cinema_reel(TheaterCanvas *stage, int col, int row, int phase) {
    static const int spokes[4][2] = {{1, 1}, {6, 1}, {6, 6}, {1, 6}};
    theater_block(stage, col+2, row, 8, 12, 0x637199);
    theater_block(stage, col, row+2, 12, 8, 0x637199);
    theater_block(stage, col+spokes[phase][0], row+spokes[phase][1], 4, 4, 0xf5d898);
    theater_block(stage, col+5, row+5, 2, 2, 0x323d53);
}

static void paint_cinema(TheaterCanvas *stage, PetTheater theater, uint64_t age) {
    int lit = age >= cinema_light_ms && age < cinema_end_ms;
    int rewinding = age >= cinema_rewind_ms && age < cinema_end_ms;
    unsigned film = cinema_film_time(age);
    if (theater.role == theater_lead) {
        int col = theater_position(age, 0, cinema_light_ms, 18, 93);
        theater_pet(stage, col, 43, 1, 0, (int)(age/125 % 2), rewinding ? 2 : 0);
        theater_block(stage, 158, 56, 43, 20, 0x323d53);
        theater_block(stage, 161, 58, 37, 12, 0x637199);
        theater_block(stage, 198, 60, 9, 8, lit ? 0xf5d898 : 0x637199);
        theater_block(stage, 165, 76, 6, 10, 0x323d53);
        theater_block(stage, 190, 76, 6, 10, 0x323d53);
        int phase = (int)((age < cinema_launch_ms ? age / 180 : film / 120) % 4);
        cinema_reel(stage, 161, 43, phase);
        cinema_reel(stage, 178, 41, (phase + 1) % 4);
        int handle = age / 120 % 2 ? 3 : -3;
        theater_block(stage, 154, 64+handle, 4, 9, 0xc69274);
        if (lit) {
            for (int ray = -2; ray <= 2; ++ray) {
                for (int dash = 0; dash < 6; ++dash) {
                    theater_block(stage, 207+dash*7, 63+ray*(dash+1), 4, 1, 0xeccc8f);
                }
            }
        }
        if (rewinding) theater_spark(stage, 152, 28, 0xffb78d);
    } else if (theater.role == theater_guest && lit) {
        theater_block(stage, 67, 3, 114, 46, 0x434564);
        theater_block(stage, 70, 6, 108, 40, 0x313955);
        theater_block(stage, 74, 10, 100, 32, 0x506076);
        theater_block(stage, 115, 26, 19, 15, 0xa75a76);
        theater_block(stage, 115, 26, 19, 3, 0xfac28e);
        theater_block(stage, 119, 30, 2, 10, 0xe2a292);
        theater_block(stage, 128, 30, 2, 10, 0xe2a292);
        for (int kernel = 0; kernel < 6; ++kernel) {
            int progress = (int)film - kernel * 240;
            if (progress <= 0) continue;
            if (progress > 1950) progress = 1950;
            int col = 124 + progress * (kernel % 2 ? -1 : 1) * (15 + 5*kernel) / 1950;
            int row = 23 - 16 * progress * (1950-progress) / (975*975) + progress / 220;
            theater_block(stage, col, row, 4, 3, 0xffe2a4);
            theater_block(stage, col+1, row-1, 2, 1, 0xfff1c7);
        }
        theater_pet(stage, 89, 46, 1, 0, 0, rewinding ? 3 : 0);
        if (rewinding) {
            for (int chevron = 0; chevron < 2; ++chevron) {
                for (int line = 0; line < 5; ++line) {
                    int offset = line < 3 ? 2-line : line-2;
                    theater_block(stage, 75+chevron*6+offset, 11+line, 2, 1, 0xffe2a4);
                }
            }
        }
    }
}

static void paint_theater(void *canvas, PetRect rect, PetTheater theater, uint64_t now) {
    uint64_t age = now - theater.started;
    TheaterCanvas stage = {canvas, rect, 0, 0, theater.left};
    if (!theater_live(theater, now)) return;
    if (theater.story == theater_cinema) {
        paint_cinema(&stage, theater, age);
        return;
    }
    if (theater_is_moving(theater.story)) {
        paint_movers(&stage, theater, age);
        return;
    }
    int right = theater.role == theater_guest || (theater.role == theater_solo && age >= 5400
        && (theater.story != theater_fishing || age < 9250));
    theater_block(&stage, 0, 0, theater_width, theater_height, 0x202b43);
    theater_block(&stage, 0, 0, theater_width, 2, right ? 0xc49ce5 : 0x69d7c4);
    theater_block(&stage, 0, 84, theater_width, theater_height - 84, 0x182238);
    theater_block(&stage, 0, 84, theater_width, 1, 0x42536f);
    for (int mark = 0; mark < 2; ++mark) {
        theater_block(&stage, 106 + mark * 17, 91, 13, 3,
                      mark == right ? 0xa2e3d7 : 0x465975);
    }
    if (theater.story == theater_vending) theater_vending_scene(&stage, age, right);
    else if (theater.story == theater_fishing) theater_fishing_scene(&stage, age, right);
    else theater_desk_scene(&stage, age, right, theater.dog);
}
