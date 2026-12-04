#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "pet_scene.h"

static HWND cat;
static HWND home_window;
static HWND reminder_window;
static PetScene scene;
static PetPose pose;
static PetReminders reminders;
static int dog_skin;
static int reminder_skin, reminder_card;
static int painted_skin;
static int painted_home, painted_home_skin;
static POINT position;
static POINT home_position;
static const wchar_t cat_class[] = L"EryFlowDesktopCat";

static void fill_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    RECT block = {col, row, col+width, row+height};
    SetDCBrushColor((HDC)canvas, RGB(color >> 16, (color >> 8) & 255, color & 255));
    FillRect((HDC)canvas, &block, (HBRUSH)GetStockObject(DC_BRUSH));
}

static LRESULT CALLBACK cat_proc(HWND window, UINT message, WPARAM param, LPARAM data) {
    if (message == WM_TIMER) {
        RECT work;
        PetPose next = pet_pose(scene, GetTickCount64());
        int redraw = !pose.visible || pose.sleeping || !same_sprite(pose, next) || painted_skin != dog_skin;
        int redraw_home = !same_home(pose, next) || painted_home != scene.home || painted_home_skin != dog_skin;
        pose = next;
        if (!SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0)) {
            if (home_window && IsWindowVisible(home_window)) ShowWindow(home_window, SW_HIDE);
            if (IsWindowVisible(window)) ShowWindow(window, SW_HIDE);
            return 0;
        }
        int travel = work.right-work.left-pet_width;
        int bottom = work.bottom-pet_height-2;
        if (home_window) {
            POINT next_home = {work.left + (int)(travel * pet_home_position), bottom};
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
                && SetWindowPos(window, NULL, next_position.x, next_position.y, 0, 0,
                                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER | (visible ? 0 : SWP_SHOWWINDOW))) {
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
            paint_home(canvas, fill_pixel, scene.home, pose, dog_skin);
            painted_home = scene.home;
            painted_home_skin = dog_skin;
        } else {
            paint_pet(canvas, fill_pixel, pose, dog_skin);
            painted_skin = dog_skin;
        }
        EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(window, message, param, data);
}

void ery_pet_stop(void) {
    if (home_window) { DestroyWindow(home_window); home_window = NULL; }
    if (cat) { DestroyWindow(cat); cat = NULL; }
    scene = (PetScene){0};
    pose = (PetPose){0};
}

static HWND create_overlay(HINSTANCE instance, const wchar_t *class_name, int width, int height) {
    HWND window = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST, class_name, L"", WS_POPUP, 0,0,width,height,NULL,NULL,instance,NULL);
    if (window && !SetLayeredWindowAttributes(window, RGB(0,0,0), 0, LWA_COLORKEY)) {
        DestroyWindow(window);
        return NULL;
    }
    return window;
}

int ery_pet_update(int slot, int count, uint64_t elapsed, int mode, int dog, int home) {
    dog_skin = dog;
    set_scene(&scene, slot, count, elapsed, mode, GetTickCount64());
    scene.home = home;
    if (!home && home_window) { DestroyWindow(home_window); home_window = NULL; }
    if (cat && (!home || home_window)) return 1;
    HINSTANCE instance = GetModuleHandleW(NULL);
    if (!cat) {
        WNDCLASSW cls = {0};
        cls.lpfnWndProc = cat_proc; cls.hInstance = instance; cls.lpszClassName = cat_class;
        if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return 0;
        cat = create_overlay(instance, cat_class, pet_width, pet_height);
        if (!cat || !SetTimer(cat, 1, 16, NULL)) { ery_pet_stop(); return 0; }
    }
    if (home && !(home_window = create_overlay(instance, cat_class, pet_width, pet_height))) { ery_pet_stop(); return 0; }
    SendMessageW(cat, WM_TIMER, 1, 0);
    return 1;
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
