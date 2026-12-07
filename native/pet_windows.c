#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <windowsx.h>
#include "pet_scene.h"
#include "pet_theater.h"

static HWND cat;
static HWND home_window;
static UINT_PTR overlay_retry_timer;
static HWND reminder_window;
static HWND theater_window;
static HWND lounge_window;
static PetScene scene;
static PetPose pose;
static PetPat pat;
static int pet_clickable, pet_pressed;
static PetReminders reminders;
static PetTheater theater;
static int lounge_stock, lounge_left, lounge_frame;
static uint64_t lounge_started;
static int reminder_skin, reminder_card;
static int painted_skin;
static int painted_home, painted_home_skin;
static int news_badge;
static POINT position;
static POINT home_position;
static const wchar_t cat_class[] = L"EryFlowDesktopCat";

typedef struct {
    int active, refresh, reset, shutdown;
    int slot, count, mode, skin, home, home_percent, clickable, unread;
    uint64_t elapsed, sampled_at;
    void (*todo_handler)(void);
} PetInput;

static SRWLOCK input_lock = SRWLOCK_INIT;
static PetInput pet_input;
static int overlay_running = 1;
static HANDLE pet_thread, pet_wake;

static void fill_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    RECT block = {col, row, col+width, row+height};
    SetDCBrushColor((HDC)canvas, RGB(color >> 16, (color >> 8) & 255, color & 255));
    FillRect((HDC)canvas, &block, (HBRUSH)GetStockObject(DC_BRUSH));
}

static void set_clickthrough(HWND window, int through) {
    LONG_PTR style = GetWindowLongPtrW(window, GWL_EXSTYLE);
    LONG_PTR next = through ? style | WS_EX_TRANSPARENT : style & ~WS_EX_TRANSPARENT;
    if (next != style) SetWindowLongPtrW(window, GWL_EXSTYLE, next);
}

static void release_pet(HWND window) {
    pet_pressed = 0;
    if (GetCapture() == window) ReleaseCapture();
}

static LRESULT CALLBACK cat_proc(HWND window, UINT message, WPARAM param, LPARAM data) {
    if (message == WM_TIMER) {
        RECT work;
        uint64_t now = GetTickCount64();
        PetPose next = pat_pose(&pat, scene, now);
        int interactive = pet_clickable && pet_can_pat(scene, next, now);
        if (!interactive && pet_pressed) release_pet(window);
        set_clickthrough(window, !interactive);
        int redraw = !pose.visible || pose.sleeping || !same_sprite(pose, next) || painted_skin != scene.skin;
        int redraw_home = !same_home(pose, next) || painted_home != scene.home || painted_home_skin != scene.skin;
        pose = next;
        if (!SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0)) {
            if (pet_pressed) release_pet(window);
            if (home_window && IsWindowVisible(home_window)) ShowWindow(home_window, SW_HIDE);
            if (IsWindowVisible(window)) ShowWindow(window, SW_HIDE);
            return 0;
        }
        int travel = work.right-work.left-pet_width;
        int bottom = work.bottom-pet_height-2;
        if (home_window) {
            POINT next_home = {work.left + (int)(travel * pet_home_position(scene)), bottom};
            int home_visible = IsWindowVisible(home_window);
            if ((!home_visible || home_position.x != next_home.x || home_position.y != next_home.y)
                && SetWindowPos(home_window, window, next_home.x, next_home.y, 0, 0,
                                SWP_NOACTIVATE | SWP_NOSIZE | (home_visible ? SWP_NOZORDER : SWP_SHOWWINDOW))) {
                home_position = next_home;
            }
            if (redraw_home || !home_visible) InvalidateRect(home_window, NULL, FALSE);
        }
        if (!pose.visible || pose.sleeping) {
            if (IsWindowVisible(window)) ShowWindow(window, SW_HIDE);
        } else {
            POINT next_position = {work.left + (int)(travel*pose.position), bottom};
            int visible = IsWindowVisible(window);
            if ((!visible || position.x != next_position.x || position.y != next_position.y)
                && SetWindowPos(window, HWND_TOPMOST, next_position.x, next_position.y, 0, 0,
                                SWP_NOACTIVATE | SWP_NOSIZE | (visible ? SWP_NOZORDER : SWP_SHOWWINDOW))) {
                position = next_position;
            }
            if (redraw || !visible) InvalidateRect(window, NULL, FALSE);
        }
        return 0;
    }
    if (message == WM_PAINT) {
        PAINTSTRUCT paint;
        HDC canvas = BeginPaint(window, &paint);
        FillRect(canvas, &paint.rcPaint, (HBRUSH)GetStockObject(BLACK_BRUSH));
        if (window == home_window) {
            paint_home(canvas, fill_pixel, scene.home, pose, scene.skin);
            if (news_badge) paint_news_badge(canvas, fill_pixel);
            painted_home = scene.home;
            painted_home_skin = scene.skin;
        } else {
            paint_pet(canvas, fill_pixel, pose, scene.skin);
            painted_skin = scene.skin;
        }
        EndPaint(window, &paint);
        return 0;
    }
    if (window == cat) {
        if (message == WM_MOUSEACTIVATE) return MA_NOACTIVATE;
        if (message == WM_NCHITTEST) {
            POINT point = {GET_X_LPARAM(data), GET_Y_LPARAM(data)};
            if (pet_clickable && pet_can_pat(scene, pose, GetTickCount64())
                && ScreenToClient(window, &point) && pet_hit(pose, scene.skin, point.x, point.y)) return HTCLIENT;
            return HTTRANSPARENT;
        }
        if (message == WM_LBUTTONDOWN) {
            if (pet_clickable && pet_can_pat(scene, pose, GetTickCount64())
                && pet_hit(pose, scene.skin, GET_X_LPARAM(data), GET_Y_LPARAM(data))) {
                pet_pressed = 1;
                SetCapture(window);
            }
            return 0;
        }
        if (message == WM_LBUTTONUP && pet_pressed) {
            release_pet(window);
            if (pet_clickable && pet_hit(pose, scene.skin, GET_X_LPARAM(data), GET_Y_LPARAM(data))
                && pet_pat(&pat, scene, pose, GetTickCount64())) SendMessageW(window, WM_TIMER, 1, 0);
            return 0;
        }
        if (message == WM_RBUTTONUP) {
            if (pet_todo_handler && pet_clickable && pet_can_pat(scene, pose, GetTickCount64())
                && pet_hit(pose, scene.skin, GET_X_LPARAM(data), GET_Y_LPARAM(data))) pet_todo_handler();
            return 0;
        }
        if (message == WM_CAPTURECHANGED) pet_pressed = 0;
        if (message == WM_CANCELMODE && pet_pressed) release_pet(window);
    } else if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(window, message, param, data);
}

static void destroy_pet_windows(void) {
    if (home_window) { DestroyWindow(home_window); home_window = NULL; }
    if (cat) { release_pet(cat); DestroyWindow(cat); cat = NULL; }
    pose = (PetPose){0};
    pat = (PetPat){0};
}

static void stop_overlay_retry(void) {
    if (overlay_retry_timer) {
        KillTimer(NULL, overlay_retry_timer);
        overlay_retry_timer = 0;
    }
}

static void stop_pet_windows(void) {
    stop_overlay_retry();
    destroy_pet_windows();
    scene = (PetScene){0};
}

static void set_news_badge(int unread) {
    if (news_badge == unread) return;
    news_badge = unread;
    if (home_window) InvalidateRect(home_window, NULL, FALSE);
}

static HWND create_overlay(HINSTANCE instance, const wchar_t *class_name, int width, int height) {
    HWND window = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST, class_name, L"", WS_POPUP, 0,0,width,height,NULL,NULL,instance,NULL);
    if (window && !SetLayeredWindowAttributes(window, RGB(0,0,0), 0, LWA_COLORKEY)) {
        DestroyWindow(window);
        return NULL;
    }
    return window;
}

static int create_pet_windows(void) {
    HINSTANCE instance = GetModuleHandleW(NULL);
    if (!cat) {
        WNDCLASSW cls = {0};
        cls.lpfnWndProc = cat_proc; cls.hInstance = instance; cls.lpszClassName = cat_class;
        if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return 0;
        cat = create_overlay(instance, cat_class, pet_width, pet_height);
        if (!cat || !SetTimer(cat, 1, 16, NULL)) { destroy_pet_windows(); return 0; }
    }
    if (scene.home && !home_window && !(home_window = create_overlay(instance, cat_class, pet_width, pet_height))) {
        destroy_pet_windows();
        return 0;
    }
    SendMessageW(cat, WM_TIMER, 1, 0);
    return 1;
}

static void CALLBACK retry_pet_windows(HWND window, UINT message, UINT_PTR timer, DWORD time) {
    if (timer == overlay_retry_timer && create_pet_windows()) {
        stop_overlay_retry();
        AcquireSRWLockExclusive(&input_lock);
        overlay_running = 1;
        ReleaseSRWLockExclusive(&input_lock);
    }
}

static int update_pet_windows(PetInput input) {
    int changed = pet_clickable != input.clickable;
    pet_clickable = input.clickable;
    if (!pet_clickable) pat.ends = 0;
    uint64_t now = GetTickCount64();
    uint64_t delay = now - input.sampled_at;
    uint64_t elapsed = UINT64_MAX - input.elapsed < delay ? UINT64_MAX : input.elapsed + delay;
    set_scene(&scene, input.slot, input.count, elapsed, input.mode, now);
    scene.skin = input.skin;
    scene.home = input.home;
    scene.home_percent = input.home_percent;
    if (!scene.home && home_window) { DestroyWindow(home_window); home_window = NULL; }
    if (cat && (!scene.home || home_window)) {
        if (changed) SendMessageW(cat, WM_TIMER, 1, 0);
        return 1;
    }
    if (overlay_retry_timer) return 0;
    if (create_pet_windows()) return 1;
    overlay_retry_timer = SetTimer(NULL, 0, 500, retry_pet_windows);
    return 0;
}

static DWORD WINAPI run_pet_windows(LPVOID wake_event) {
    HANDLE wake = wake_event;
    for (;;) {
        DWORD result = MsgWaitForMultipleObjectsEx(1, &wake, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        if (result == WAIT_OBJECT_0) {
            AcquireSRWLockExclusive(&input_lock);
            PetInput input = pet_input;
            pet_input.refresh = pet_input.reset = 0;
            ReleaseSRWLockExclusive(&input_lock);
            if (input.shutdown) break;
            if (input.reset) stop_pet_windows();
            pet_todo_handler = input.todo_handler;
            set_news_badge(input.unread);
            if (input.refresh || input.reset) {
                int running = !input.active || update_pet_windows(input);
                AcquireSRWLockExclusive(&input_lock);
                overlay_running = running;
                ReleaseSRWLockExclusive(&input_lock);
            }
        } else if (result != WAIT_OBJECT_0 + 1) {
            break;
        }
        MSG message;
        while (PeekMessageW(&message, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    stop_pet_windows();
    pet_todo_handler = NULL;
    AcquireSRWLockExclusive(&input_lock);
    overlay_running = 0;
    ReleaseSRWLockExclusive(&input_lock);
    return 0;
}

static int start_pet_thread(void) {
    if (pet_thread) return 1;
    pet_wake = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (!pet_wake) return 0;
    pet_thread = CreateThread(NULL, 0, run_pet_windows, pet_wake, 0, NULL);
    if (!pet_thread) {
        CloseHandle(pet_wake);
        pet_wake = NULL;
        return 0;
    }
    return 1;
}

int ery_pet_update(int slot, int count, uint64_t elapsed, int mode, int skin, int home, int home_percent, int clickable) {
    if (!start_pet_thread()) return 0;
    AcquireSRWLockExclusive(&input_lock);
    pet_input.active = pet_input.refresh = 1;
    pet_input.slot = slot;
    pet_input.count = count;
    pet_input.elapsed = elapsed;
    pet_input.sampled_at = GetTickCount64();
    pet_input.mode = mode;
    pet_input.skin = skin;
    pet_input.home = home;
    pet_input.home_percent = home_percent;
    pet_input.clickable = clickable;
    int running = overlay_running;
    ReleaseSRWLockExclusive(&input_lock);
    SetEvent(pet_wake);
    return running;
}

void ery_pet_stop(void) {
    AcquireSRWLockExclusive(&input_lock);
    pet_input.active = 0;
    pet_input.reset = 1;
    overlay_running = 1;
    ReleaseSRWLockExclusive(&input_lock);
    if (pet_wake) SetEvent(pet_wake);
}

void ery_pet_shutdown(void) {
    if (pet_thread) {
        AcquireSRWLockExclusive(&input_lock);
        pet_input.shutdown = 1;
        ReleaseSRWLockExclusive(&input_lock);
        SetEvent(pet_wake);
        WaitForSingleObject(pet_thread, INFINITE);
        CloseHandle(pet_thread);
        CloseHandle(pet_wake);
        pet_thread = pet_wake = NULL;
    }
    pet_input = (PetInput){0};
    overlay_running = 1;
}

void ery_pet_set_todo_handler(void (*handler)(void)) {
    AcquireSRWLockExclusive(&input_lock);
    pet_input.todo_handler = handler;
    ReleaseSRWLockExclusive(&input_lock);
    if (pet_wake) SetEvent(pet_wake);
}

void ery_pet_set_news_badge(int unread) {
    AcquireSRWLockExclusive(&input_lock);
    int changed = pet_input.unread != unread;
    pet_input.unread = unread;
    ReleaseSRWLockExclusive(&input_lock);
    if (changed && pet_wake) SetEvent(pet_wake);
}

static LRESULT CALLBACK reminder_proc(HWND window, UINT message, WPARAM param, LPARAM data) {
    if (message == WM_TIMER) {
        int card = tick_reminders(&reminders, GetTickCount64());
        if (card != reminder_card) {
            reminder_card = card;
            if (card) {
                POINT pointer = {0};
                MONITORINFO monitor = {sizeof(MONITORINFO)};
                GetCursorPos(&pointer);
                if (GetMonitorInfoW(MonitorFromPoint(pointer, MONITOR_DEFAULTTOPRIMARY), &monitor)) {
                    SetWindowPos(window, HWND_TOPMOST, monitor.rcWork.right - pet_reminder_width - 18,
                                 monitor.rcWork.bottom - pet_reminder_height - 18, 0, 0,
                                 SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW);
                    InvalidateRect(window, NULL, FALSE);
                }
            } else ShowWindow(window, SW_HIDE);
        }
        return 0;
    }
    if (message == WM_PAINT) {
        PAINTSTRUCT paint;
        HDC canvas = BeginPaint(window, &paint);
        fill_pixel(canvas, 0, 0, pet_reminder_width, pet_reminder_height, 0x233449);
        fill_pixel(canvas, 0, 0, 4, pet_reminder_height, 0x62d4c3);
        paint_pet(canvas, fill_pixel, (PetPose){0}, reminder_skin);
        HFONT font = CreateFontW(-18, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE, DEFAULT_CHARSET,
                                 OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, DEFAULT_QUALITY, DEFAULT_PITCH, L"Microsoft YaHei UI");
        HGDIOBJ previous = font ? SelectObject(canvas, font) : NULL;
        SetBkMode(canvas, TRANSPARENT);
        SetTextColor(canvas, RGB(241, 249, 255));
        const wchar_t *label = reminder_card == (pet_reminder_rest | pet_reminder_water) ? L"\u4F11\u606F\u4E00\u4E0B\uFF0C\u559D\u53E3\u6C34\u5427\uFF01"
            : reminder_card == pet_reminder_rest ? L"\u8D77\u8EAB\u4F11\u606F\u4E00\u4E0B\u5427\uFF01" : L"\u8BB0\u5F97\u559D\u53E3\u6C34\u5594\uFF01";
        RECT text = {76, 0, pet_reminder_width - 10, pet_reminder_height};
        DrawTextW(canvas, label, -1, &text, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
        if (font) { if (previous) SelectObject(canvas, previous); DeleteObject(font); }
        EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(window, message, param, data);
}

int ery_pet_reminders_configure(uint32_t rest, uint32_t water, int dog) {
    reminder_skin = dog;
    if (!rest && !water) {
        if (reminder_window) { DestroyWindow(reminder_window); reminder_window = NULL; }
        reminders = (PetReminders){0};
        reminder_card = 0;
        return 1;
    }
    if (!reminder_window) {
        HINSTANCE instance = GetModuleHandleW(NULL);
        const wchar_t *class_name = L"EryFlowPetReminder";
        WNDCLASSW cls = {0};
        cls.lpfnWndProc = reminder_proc; cls.hInstance = instance; cls.lpszClassName = class_name;
        if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return 0;
        reminder_window = create_overlay(instance, class_name, pet_reminder_width, pet_reminder_height);
        if (!reminder_window || !SetTimer(reminder_window, 1, pet_reminder_tick_ms, NULL)) {
            if (reminder_window) { DestroyWindow(reminder_window); reminder_window = NULL; }
            return 0;
        }
    }
    set_reminders(&reminders, rest, water, GetTickCount64());
    SendMessageW(reminder_window, WM_TIMER, 1, 0);
    if (reminder_card) InvalidateRect(reminder_window, NULL, FALSE);
    return 1;
}

void ery_pet_theater_stop(void) {
    if (theater_window) {
        DestroyWindow(theater_window);
        theater_window = NULL;
    }
}

static LRESULT CALLBACK theater_proc(HWND window, UINT message, WPARAM param, LPARAM data) {
    if (message == WM_TIMER) {
        if (window == lounge_window) {
            int next = theater_window && theater.role == theater_guest && theater_at_edge(theater.story)
                ? 0 : lounge_visit_frame(lounge_stock, GetTickCount64() - lounge_started);
            if (next != lounge_frame) {
                lounge_frame = next;
                InvalidateRect(window, NULL, FALSE);
            }
            return 0;
        }
        if (theater_live(theater, GetTickCount64())) InvalidateRect(window, NULL, FALSE);
        else ery_pet_theater_stop();
        return 0;
    }
    if (message == WM_PAINT) {
        PAINTSTRUCT paint;
        HDC canvas = BeginPaint(window, &paint);
        FillRect(canvas, &paint.rcPaint, (HBRUSH)GetStockObject(BLACK_BRUSH));
        if (window == lounge_window) paint_lounge(canvas, fill_pixel, lounge_stock, lounge_left, lounge_frame);
        else paint_theater(canvas, fill_pixel, theater, GetTickCount64());
        EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(window, message, param, data);
}

static HWND create_theater_overlay(void) {
    HINSTANCE instance = GetModuleHandleW(NULL);
    const wchar_t *class_name = L"EryFlowPetTheater";
    WNDCLASSW cls = {0};
    cls.lpfnWndProc = theater_proc;
    cls.hInstance = instance;
    cls.lpszClassName = class_name;
    if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return NULL;
    return create_overlay(instance, class_name, theater_width, theater_height);
}

static int place_theater_overlay(HWND window, RECT work, int from_left, int inset) {
    int col = from_left ? work.left + inset : work.right - theater_width - inset;
    int row = work.bottom - theater_height - pet_reminder_height - 36;
    return SetWindowPos(window, HWND_TOPMOST, col, row, 0, 0,
                        SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW);
}

int ery_pet_theater_play(int story, int role, int dog, int left) {
    ery_pet_theater_stop();
    int at_edge = theater_at_edge(story);
    POINT pointer = {0};
    MONITORINFO monitor = {sizeof(MONITORINFO)};
    if (at_edge) {
        if (!SystemParametersInfoW(SPI_GETWORKAREA, 0, &monitor.rcWork, 0)) return 0;
    } else {
        GetCursorPos(&pointer);
        if (!GetMonitorInfoW(MonitorFromPoint(pointer, MONITOR_DEFAULTTOPRIMARY), &monitor)) return 0;
    }
    theater = (PetTheater){story, role, dog, GetTickCount64(), left};
    theater_window = create_theater_overlay();
    int inset = at_edge ? 0 : 18;
    int from_left = (role == theater_guest) != (left != 0);
    if (!theater_window || !SetTimer(theater_window, 1, theater_tick_ms, NULL)
        || !place_theater_overlay(theater_window, monitor.rcWork, from_left, inset)) {
        ery_pet_theater_stop();
        return 0;
    }
    return 1;
}

int ery_pet_lounge_set(int stock, int left) {
    if (!stock) {
        if (lounge_window) { DestroyWindow(lounge_window); lounge_window = NULL; }
        return 1;
    }
    RECT work;
    if (!SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0)) return 0;
    if (!lounge_window) {
        lounge_window = create_theater_overlay();
        if (!lounge_window) return 0;
        if (!SetTimer(lounge_window, 1, lounge_tick_ms, NULL)) {
            DestroyWindow(lounge_window);
            lounge_window = NULL;
            return 0;
        }
        lounge_started = GetTickCount64();
        lounge_frame = 0;
    }
    lounge_stock = stock;
    lounge_left = left;
    if (!place_theater_overlay(lounge_window, work, !left, 0)) return 0;
    InvalidateRect(lounge_window, NULL, FALSE);
    return 1;
}
