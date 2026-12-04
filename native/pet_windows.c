#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "pet_scene.h"

static HWND cat;
static PetScene scene;
static PetPose pose;
static int dog_skin;
static const wchar_t cat_class[] = L"EryFlowDesktopCat";

static void fill_pixel(void *canvas, int col, int row, int width, int height, unsigned color) {
    RECT block = {col, row, col+width, row+height};
    SetDCBrushColor((HDC)canvas, RGB(color >> 16, (color >> 8) & 255, color & 255));
    FillRect((HDC)canvas, &block, (HBRUSH)GetStockObject(DC_BRUSH));
}

static LRESULT CALLBACK cat_proc(HWND window, UINT message, WPARAM param, LPARAM data) {
    if (message == WM_TIMER) {
        RECT work;
        pose = pet_pose(scene, GetTickCount64());
        if (!pose.visible || !SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0)) {
            if (IsWindowVisible(window)) ShowWindow(window, SW_HIDE);
        } else {
            SetWindowPos(window, HWND_TOPMOST, work.left + (int)((work.right-work.left-pet_width)*pose.position), work.bottom-pet_height-2, pet_width, pet_height, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            InvalidateRect(window, NULL, FALSE);
        }
        return 0;
    }
    if (message == WM_PAINT) {
        PAINTSTRUCT paint;
        HDC canvas = BeginPaint(window, &paint);
        FillRect(canvas, &paint.rcPaint, (HBRUSH)GetStockObject(BLACK_BRUSH));
        paint_pet(canvas, fill_pixel, pose, dog_skin);
        EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(window, message, param, data);
}

void ery_pet_stop(void) {
    if (cat) { DestroyWindow(cat); cat = NULL; }
    scene = (PetScene){0};
}

int ery_pet_update(int slot, int count, uint64_t elapsed, int mode, int dog) {
    dog_skin = dog;
    set_scene(&scene, slot, count, elapsed, mode, GetTickCount64());
    if (cat) return 1;
    HINSTANCE instance = GetModuleHandleW(NULL);
    WNDCLASSW cls = {0};
    cls.lpfnWndProc = cat_proc; cls.hInstance = instance; cls.lpszClassName = cat_class;
    if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return 0;
    cat = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, cat_class, L"", WS_POPUP, 0,0,pet_width,pet_height,NULL,NULL,instance,NULL);
    if (!cat || !SetLayeredWindowAttributes(cat, RGB(0,0,0), 0, LWA_COLORKEY) || !SetTimer(cat, 1, 50, NULL)) { ery_pet_stop(); return 0; }
    return 1;
}
