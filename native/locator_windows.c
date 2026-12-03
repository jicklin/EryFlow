#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include "locator_taps.h"

static HWND overlay;
static HHOOK listener;
static ULONGLONG started;
static const wchar_t window_class[] = L"EryFlowPointerPulse";
enum { pulse_size = 140, pulse_ms = 640 };

static LRESULT CALLBACK pulse_proc(HWND window, UINT message, WPARAM param, LPARAM data) {
    if (message == WM_APP + 1) {
        CURSORINFO cursor = { sizeof(CURSORINFO) };
        if (!GetCursorInfo(&cursor) || !(cursor.flags & CURSOR_SHOWING)) return 0;
        started = GetTickCount64();
        SetWindowPos(window, HWND_TOPMOST, cursor.ptScreenPos.x - pulse_size/2,
                     cursor.ptScreenPos.y - pulse_size/2, pulse_size, pulse_size,
                     SWP_NOACTIVATE | SWP_SHOWWINDOW);
        SetTimer(window, 1, 20, NULL);
        InvalidateRect(window, NULL, FALSE);
        return 0;
    }
    if (message == WM_TIMER) {
        if (GetTickCount64() - started >= pulse_ms) {
            KillTimer(window, 1);
            ShowWindow(window, SW_HIDE);
        } else InvalidateRect(window, NULL, FALSE);
        return 0;
    }
    if (message == WM_PAINT) {
        PAINTSTRUCT paint;
        HDC canvas = BeginPaint(window, &paint);
        FillRect(canvas, &paint.rcPaint, (HBRUSH)GetStockObject(BLACK_BRUSH));
        int radius = 10 + (int)((GetTickCount64() - started) % pulse_ms) * 55 / pulse_ms;
        int center = pulse_size / 2;
        HPEN pen = CreatePen(PS_SOLID, 4, RGB(52,223,207));
        HGDIOBJ old_pen = SelectObject(canvas, pen);
        HGDIOBJ old_brush = SelectObject(canvas, GetStockObject(NULL_BRUSH));
        Ellipse(canvas, center-radius, center-radius, center+radius, center+radius);
        SelectObject(canvas, old_brush);
        SelectObject(canvas, old_pen);
        DeleteObject(pen);
        EndPaint(window, &paint);
        return 0;
    }
    if (message == WM_NCHITTEST) return HTTRANSPARENT;
    return DefWindowProcW(window, message, param, data);
}

static LRESULT CALLBACK on_key(int code, WPARAM message, LPARAM data) {
    if (code == HC_ACTION) {
        DWORD key = ((const KBDLLHOOKSTRUCT *)data)->vkCode;
        if (key == VK_LCONTROL || key == VK_RCONTROL || key == VK_CONTROL) {
            int down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
            if ((GetAsyncKeyState(VK_SHIFT) | GetAsyncKeyState(VK_MENU) |
                 GetAsyncKeyState(VK_LWIN) | GetAsyncKeyState(VK_RWIN)) & 0x8000) {
                reset_taps();
            } else if (ctrl_transition(down, GetTickCount64())) PostMessageW(overlay, WM_APP+1, 0, 0);
        } else cancel_taps();
    }
    return CallNextHookEx(NULL, code, message, data);
}

void ery_locator_stop(void) {
    if (listener) { UnhookWindowsHookEx(listener); listener = NULL; }
    if (overlay) { DestroyWindow(overlay); overlay = NULL; }
    reset_taps();
}

int ery_locator_start(void) {
    if (listener) return 1;
    HINSTANCE instance = GetModuleHandleW(NULL);
    WNDCLASSW cls = {0};
    cls.lpfnWndProc = pulse_proc;
    cls.hInstance = instance;
    cls.lpszClassName = window_class;
    if (!RegisterClassW(&cls) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) return 0;
    overlay = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                              window_class, L"", WS_POPUP, 0,0,pulse_size,pulse_size,
                              NULL,NULL,instance,NULL);
    if (overlay && SetLayeredWindowAttributes(overlay, RGB(0,0,0), 0, LWA_COLORKEY))
        listener = SetWindowsHookExW(WH_KEYBOARD_LL, on_key, instance, 0);
    if (!listener) { ery_locator_stop(); return 0; }
    return 1;
}
