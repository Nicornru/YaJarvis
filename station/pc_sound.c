/*
 * Звук с компьютера на колонку (Windows 10 и новее).
 *
 * Забирает готовый звук устройства вывода по умолчанию (WASAPI loopback) и передаёт его колонке по домашней сети.
 * Ни драйвера, ни виртуальной звуковой карты не ставит. Адрес колонки и ключ панель дописывает в конец файла при
 * скачивании: [JSON][длина u32 LE]["YJSOUND1"].
 *
 * Сборка: zig cc -target x86_64-windows-gnu -Os -s -municode -Wl,--subsystem,windows
 */
#define COBJMACROS
#define INITGUID
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <shellapi.h>
#include <mmdeviceapi.h>
#include <endpointvolume.h>
#include <audioclient.h>
#include <avrt.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define RATE 48000
#define FRAME 4                    /* стерео s16 */
#define PACKET (RATE / 100 * FRAME) /* 10 мс */
#define RING (1 << 17)             /* 0,68 с */
#define KEEP_LATE (RATE / 10 * FRAME) /* сеть встала: оставляем последние 100 мс */
#define QUIET_FRAMES (RATE / 2)    /* полсекунды нулей — передавать нечего */
#define BEAT_MS 2000

#ifndef AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
#define AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM 0x80000000
#define AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY 0x08000000
#endif

enum { ST_CONNECTING, ST_IDLE, ST_PLAYING, ST_PAUSED, ST_BUSY, ST_KEY, ST_HTTPS, ST_OLD };

static char g_host[256], g_local[256], g_key[80];
static wchar_t g_name[96] = L"колонка";
static int g_port = 8080;
static int g_console;

static volatile LONG g_state = ST_CONNECTING, g_stop, g_paused, g_both;
static HWND g_wnd;
static HANDLE g_more; /* в кольце появился звук */

/* Кольцо между захватом и сетью: один пишет, один читает. */
static uint8_t g_ring[RING];
static volatile LONG g_head, g_tail;

static void note(const char *text) {
    if (g_console) { fprintf(stderr, "%s\n", text); fflush(stderr); }
}

static void set_state(LONG state) {
    if (InterlockedExchange(&g_state, state) != state && g_wnd) PostMessageW(g_wnd, WM_APP + 1, 0, 0);
}

/* ---- Громкость компьютера: пока звук идёт на колонку, сам компьютер молчит ---- */

static const wchar_t *REG_APP = L"Software\\YaJarvisSound";
static CRITICAL_SECTION g_mute_lock;
static IAudioEndpointVolume *g_quiet; /* устройство, которое заглушили мы, а не человек */

/* id == NULL — устройство по умолчанию. Имя заглушенного помним в реестре: программу могут убить. */
static IAudioEndpointVolume *endpoint_volume(const wchar_t *id, wchar_t **name) {
    IMMDeviceEnumerator *all = NULL;
    IMMDevice *dev = NULL;
    IAudioEndpointVolume *vol = NULL;
    if (SUCCEEDED(CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &IID_IMMDeviceEnumerator, (void **)&all))) {
        HRESULT hr = id ? IMMDeviceEnumerator_GetDevice(all, id, &dev)
                        : IMMDeviceEnumerator_GetDefaultAudioEndpoint(all, eRender, eConsole, &dev);
        if (SUCCEEDED(hr)) {
            IMMDevice_Activate(dev, &IID_IAudioEndpointVolume, CLSCTX_ALL, NULL, (void **)&vol);
            if (name) IMMDevice_GetId(dev, name);
            IMMDevice_Release(dev);
        }
        IMMDeviceEnumerator_Release(all);
    }
    return vol;
}

static void mute_computer(int on) {
    EnterCriticalSection(&g_mute_lock);
    if (on && !g_quiet) {
        wchar_t *id = NULL;
        BOOL already = TRUE;
        IAudioEndpointVolume *vol = endpoint_volume(NULL, &id);
        if (vol) IAudioEndpointVolume_GetMute(vol, &already);
        if (!already && id) {
            RegSetKeyValueW(HKEY_CURRENT_USER, REG_APP, L"Muted", REG_SZ, id, (DWORD)(wcslen(id) + 1) * sizeof *id);
            if (SUCCEEDED(IAudioEndpointVolume_SetMute(vol, TRUE, NULL))) g_quiet = vol;
        }
        if (vol && !g_quiet) IAudioEndpointVolume_Release(vol);
        CoTaskMemFree(id);
    } else if (!on && g_quiet) {
        IAudioEndpointVolume_SetMute(g_quiet, FALSE, NULL);
        IAudioEndpointVolume_Release(g_quiet);
        g_quiet = NULL;
        RegDeleteKeyValueW(HKEY_CURRENT_USER, REG_APP, L"Muted");
    }
    LeaveCriticalSection(&g_mute_lock);
}

/* Прошлый раз программу убили, не дав вернуть звук. */
static void heal_mute(void) {
    wchar_t id[256];
    DWORD size = sizeof id;
    if (RegGetValueW(HKEY_CURRENT_USER, REG_APP, L"Muted", RRF_RT_REG_SZ, NULL, id, &size)) return;
    g_quiet = endpoint_volume(id, NULL);
    mute_computer(0);
}

static LONG WINAPI on_crash(EXCEPTION_POINTERS *info) {
    (void)info;
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    mute_computer(0);
    return EXCEPTION_EXECUTE_HANDLER;
}

/* ---- Захват ---- */

static void ring_write(const uint8_t *data, uint32_t bytes) {
    LONG head = g_head, room = RING - 1 - ((head - g_tail) & (RING - 1));
    if ((LONG)bytes > room) return; /* сеть стоит: свежий звук важнее, место освободит сетевой поток */
    for (uint32_t done = 0; done < bytes;) {
        uint32_t part = RING - (uint32_t)head;
        if (part > bytes - done) part = bytes - done;
        if (data) memcpy(g_ring + head, data + done, part);
        else memset(g_ring + head, 0, part);
        done += part;
        head = (head + (LONG)part) & (RING - 1);
    }
    InterlockedExchange(&g_head, head);
    SetEvent(g_more);
}

static int silent(const uint8_t *data, uint32_t bytes) {
    const uint32_t *word = (const uint32_t *)data;
    for (uint32_t i = 0; i < bytes / 4; i++)
        if (word[i]) return 0;
    return 1;
}

static int same_device(IMMDeviceEnumerator *all, const wchar_t *id) {
    IMMDevice *dev = NULL;
    wchar_t *now = NULL;
    int same = 0;
    if (!id) return 0;
    if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(all, eRender, eConsole, &dev))) {
        if (SUCCEEDED(IMMDevice_GetId(dev, &now))) same = !wcscmp(now, id);
        CoTaskMemFree(now);
        IMMDevice_Release(dev);
    }
    return same;
}

static wchar_t *default_device_id(IMMDeviceEnumerator *all) {
    IMMDevice *dev = NULL;
    wchar_t *id = NULL;
    if (SUCCEEDED(IMMDeviceEnumerator_GetDefaultAudioEndpoint(all, eRender, eConsole, &dev))) {
        IMMDevice_GetId(dev, &id);
        IMMDevice_Release(dev);
    }
    return id;
}

/* ---- Process Loopback (Windows 10 20348+ / Windows 11): заглушение выхода не обнуляет захват ---- */

typedef struct {
    DWORD activation_type;
    DWORD target_pid;
    DWORD loopback_mode;
} MyProcLoopbackParams;

typedef struct MyAsyncOp MyAsyncOp;
typedef struct MyAsyncOpVtbl {
    HRESULT (STDMETHODCALLTYPE *QueryInterface)(MyAsyncOp *, REFIID, void **);
    ULONG (STDMETHODCALLTYPE *AddRef)(MyAsyncOp *);
    ULONG (STDMETHODCALLTYPE *Release)(MyAsyncOp *);
    HRESULT (STDMETHODCALLTYPE *GetActivateResult)(MyAsyncOp *, HRESULT *, IUnknown **);
} MyAsyncOpVtbl;
struct MyAsyncOp { MyAsyncOpVtbl *lpVtbl; };

typedef struct MyActivateHandler MyActivateHandler;
typedef struct MyActivateHandlerVtbl {
    HRESULT (STDMETHODCALLTYPE *QueryInterface)(MyActivateHandler *, REFIID, void **);
    ULONG (STDMETHODCALLTYPE *AddRef)(MyActivateHandler *);
    ULONG (STDMETHODCALLTYPE *Release)(MyActivateHandler *);
    HRESULT (STDMETHODCALLTYPE *ActivateCompleted)(MyActivateHandler *, MyAsyncOp *);
} MyActivateHandlerVtbl;
struct MyActivateHandler {
    MyActivateHandlerVtbl *lpVtbl;
    LONG refs;
    CRITICAL_SECTION lock;
    HANDLE done;
    HRESULT result;
    IAudioClient *client;
};

typedef HRESULT (WINAPI *PFN_ActivateAudioInterfaceAsync)(
    LPCWSTR deviceInterfacePath, REFIID riid, PROPVARIANT *activationParams,
    IUnknown *completionHandler, MyAsyncOp **activationOperation);

static const GUID MY_IID_IAgileObject =
    {0x94ea2b94, 0xe9cc, 0x49e0, {0xc0, 0xff, 0xee, 0x64, 0xca, 0x8f, 0x5b, 0x90}};
static const GUID MY_IID_ICompletionHandler =
    {0x41d949ab, 0x9862, 0x444a, {0x80, 0xf6, 0xc2, 0x61, 0x33, 0x4d, 0xa5, 0xeb}};

static HRESULT STDMETHODCALLTYPE act_qi(MyActivateHandler *self, REFIID riid, void **out) {
    if (!out) return E_POINTER;
    if (IsEqualIID(riid, &IID_IUnknown) || IsEqualIID(riid, &MY_IID_ICompletionHandler) ||
        IsEqualIID(riid, &MY_IID_IAgileObject)) {
        *out = self;
        InterlockedIncrement(&self->refs);
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG STDMETHODCALLTYPE act_addref(MyActivateHandler *self) {
    return (ULONG)InterlockedIncrement(&self->refs);
}

static ULONG STDMETHODCALLTYPE act_release(MyActivateHandler *self) {
    LONG left = InterlockedDecrement(&self->refs);
    if (left == 0) {
        if (self->client) IAudioClient_Release(self->client);
        if (self->done) CloseHandle(self->done);
        DeleteCriticalSection(&self->lock);
        HeapFree(GetProcessHeap(), 0, self);
    }
    return (ULONG)left;
}

static HRESULT STDMETHODCALLTYPE act_completed(MyActivateHandler *self, MyAsyncOp *op) {
    HRESULT res = E_FAIL;
    IUnknown *unk = NULL;
    IAudioClient *client = NULL;
    if (op && SUCCEEDED(op->lpVtbl->GetActivateResult(op, &res, &unk)) && SUCCEEDED(res) && unk) {
        res = unk->lpVtbl->QueryInterface(unk, &IID_IAudioClient, (void **)&client);
    }
    if (unk) unk->lpVtbl->Release(unk);
    EnterCriticalSection(&self->lock);
    self->result = res;
    if (self->client) IAudioClient_Release(self->client);
    self->client = client;
    LeaveCriticalSection(&self->lock);
    SetEvent(self->done);
    return S_OK;
}

static MyActivateHandlerVtbl g_act_vtbl = {act_qi, act_addref, act_release, act_completed};

static IAudioClient *open_process_loopback_client(HRESULT *out_hr) {
    static HMODULE mmdev = NULL;
    static PFN_ActivateAudioInterfaceAsync pfn = NULL;
    if (!mmdev) {
        mmdev = LoadLibraryW(L"mmdevapi.dll");
        if (mmdev) pfn = (PFN_ActivateAudioInterfaceAsync)(void *)GetProcAddress(mmdev, "ActivateAudioInterfaceAsync");
    }
    if (!pfn) { *out_hr = E_NOTIMPL; return NULL; }

    MyActivateHandler *h = (MyActivateHandler *)HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, sizeof *h);
    if (!h) { *out_hr = E_OUTOFMEMORY; return NULL; }
    h->lpVtbl = &g_act_vtbl;
    h->refs = 1;
    h->result = E_FAIL;
    InitializeCriticalSection(&h->lock);
    h->done = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (!h->done) { act_release(h); *out_hr = E_OUTOFMEMORY; return NULL; }

    MyProcLoopbackParams params = {1, GetCurrentProcessId(), 1}; /* PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE */
    PROPVARIANT pv;
    memset(&pv, 0, sizeof pv);
    pv.vt = VT_BLOB;
    pv.blob.cbSize = sizeof params;
    pv.blob.pBlobData = (BYTE *)&params;

    MyAsyncOp *op = NULL;
    HRESULT hr = pfn(L"VAD\\Process_Loopback", &IID_IAudioClient, &pv, (IUnknown *)h, &op);
    IAudioClient *client = NULL;
    if (SUCCEEDED(hr)) {
        DWORD w = WaitForSingleObject(h->done, 3000);
        if (w == WAIT_OBJECT_0) {
            EnterCriticalSection(&h->lock);
            hr = h->result;
            client = h->client;
            h->client = NULL;
            LeaveCriticalSection(&h->lock);
        } else {
            hr = HRESULT_FROM_WIN32(WAIT_TIMEOUT);
        }
    }
    if (op) op->lpVtbl->Release(op);
    act_release(h);
    *out_hr = hr;
    return client;
}

static int run_capture_loop(IMMDeviceEnumerator *all, IAudioCaptureClient *cap,
                            HANDLE ready, wchar_t **default_id, int track_default) {
    uint32_t quiet = QUIET_FRAMES;
    HRESULT hr = S_OK;
    DWORD checked = GetTickCount();
    while (!g_stop) {
        WaitForSingleObject(ready, 200);
        UINT32 packet = 0;
        while (SUCCEEDED(hr = IAudioCaptureClient_GetNextPacketSize(cap, &packet)) && packet) {
            BYTE *data;
            UINT32 frames;
            DWORD what;
            if (FAILED(hr = IAudioCaptureClient_GetBuffer(cap, &data, &frames, &what, NULL, NULL))) break;
            uint32_t bytes = frames * FRAME;
            int none = (what & AUDCLNT_BUFFERFLAGS_SILENT) || silent(data, bytes);
            quiet = none ? (quiet < QUIET_FRAMES ? quiet + frames : quiet) : 0;
            if (quiet < QUIET_FRAMES && !g_paused) ring_write(none ? NULL : data, bytes);
            IAudioCaptureClient_ReleaseBuffer(cap, frames);
        }
        if (FAILED(hr)) return 0;
        if (GetTickCount() - checked > 1000) {
            checked = GetTickCount();
            if (!same_device(all, *default_id)) {
                if (!track_default) return 1;
                mute_computer(0);
                CoTaskMemFree(*default_id);
                *default_id = default_device_id(all);
                if (g_state == ST_PLAYING && !g_both) mute_computer(1);
            }
        }
    }
    return 1;
}

/* Возвращает 1, если process loopback запустился (даже если потом прервался); 0 — нужен откат на обычный loopback. */
static int capture_process_loopback(IMMDeviceEnumerator *all) {
    HRESULT hr = E_FAIL;
    IAudioClient *client = open_process_loopback_client(&hr);
    if (!client) {
        char line[64];
        snprintf(line, sizeof line, "process loopback 0x%08lx", (unsigned long)hr);
        note(line);
        return 0;
    }
    IAudioCaptureClient *cap = NULL;
    HANDLE ready = CreateEventW(NULL, FALSE, FALSE, NULL);
    wchar_t *default_id = default_device_id(all);
    WAVEFORMATEX fmt = {WAVE_FORMAT_PCM, 2, RATE, RATE * FRAME, FRAME, 16, 0};
    DWORD base = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    hr = IAudioClient_Initialize(client, AUDCLNT_SHAREMODE_SHARED, base, 400000, 0, &fmt, NULL);
    if (FAILED(hr)) {
        DWORD conv = base | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        hr = IAudioClient_Initialize(client, AUDCLNT_SHAREMODE_SHARED, conv, 400000, 0, &fmt, NULL);
    }
    if (SUCCEEDED(hr)) hr = IAudioClient_SetEventHandle(client, ready);
    if (SUCCEEDED(hr)) hr = IAudioClient_GetService(client, &IID_IAudioCaptureClient, (void **)&cap);
    if (SUCCEEDED(hr)) hr = IAudioClient_Start(client);
    int started = SUCCEEDED(hr);
    if (!started) {
        char line[64];
        snprintf(line, sizeof line, "process init 0x%08lx", (unsigned long)hr);
        note(line);
    } else {
        note("capture process");
        run_capture_loop(all, cap, ready, &default_id, 1);
        IAudioClient_Stop(client);
    }
    if (cap) IAudioCaptureClient_Release(cap);
    IAudioClient_Release(client);
    CoTaskMemFree(default_id);
    CloseHandle(ready);
    return started;
}

/* Одно устройство вывода. Возврат — оно сменилось или пропало. */
static void capture_device(IMMDeviceEnumerator *all) {
    IMMDevice *dev = NULL;
    IAudioClient *client = NULL;
    IAudioCaptureClient *cap = NULL;
    wchar_t *id = NULL;
    HANDLE ready = CreateEventW(NULL, FALSE, FALSE, NULL);
    WAVEFORMATEX fmt = {WAVE_FORMAT_PCM, 2, RATE, RATE * FRAME, FRAME, 16, 0};
    DWORD flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
                  AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    HRESULT hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(all, eRender, eConsole, &dev);
    if (SUCCEEDED(hr)) hr = IMMDevice_GetId(dev, &id);
    if (SUCCEEDED(hr)) hr = IMMDevice_Activate(dev, &IID_IAudioClient, CLSCTX_ALL, NULL, (void **)&client);
    if (SUCCEEDED(hr)) hr = IAudioClient_Initialize(client, AUDCLNT_SHAREMODE_SHARED, flags, 400000, 0, &fmt, NULL);
    if (SUCCEEDED(hr)) hr = IAudioClient_SetEventHandle(client, ready);
    if (SUCCEEDED(hr)) hr = IAudioClient_GetService(client, &IID_IAudioCaptureClient, (void **)&cap);
    if (SUCCEEDED(hr)) hr = IAudioClient_Start(client);
    if (FAILED(hr)) {
        char line[64];
        snprintf(line, sizeof line, "capture 0x%08lx", (unsigned long)hr);
        note(line);
    } else {
        note("capture on");
        run_capture_loop(all, cap, ready, &id, 0);
        IAudioClient_Stop(client);
    }
    if (cap) IAudioCaptureClient_Release(cap);
    if (client) IAudioClient_Release(client);
    CoTaskMemFree(id);
    if (dev) IMMDevice_Release(dev);
    CloseHandle(ready);
}

static DWORD WINAPI capture_thread(void *arg) {
    (void)arg;
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    DWORD task = 0;
    AvSetMmThreadCharacteristicsW(L"Audio", &task);
    IMMDeviceEnumerator *all = NULL;
    CoCreateInstance(&CLSID_MMDeviceEnumerator, NULL, CLSCTX_ALL, &IID_IMMDeviceEnumerator, (void **)&all);
    while (all && !g_stop) {
        if (!capture_process_loopback(all)) capture_device(all);
        /* Сменили выход: старому звук возвращаем, а новый заглушит сеть вместе со следующим звуком. */
        mute_computer(0);
        if (g_state == ST_PLAYING) set_state(ST_IDLE);
        Sleep(300);
    }
    return 0;
}

/* ---- Сеть ---- */

static SOCKET dial(const char *host) {
    struct addrinfo want = {0}, *list = NULL;
    char port[8];
    snprintf(port, sizeof port, "%d", g_port);
    want.ai_family = AF_INET;
    want.ai_socktype = SOCK_STREAM;
    if (!host[0] || getaddrinfo(host, port, &want, &list)) return INVALID_SOCKET;
    SOCKET s = socket(AF_INET, SOCK_STREAM, 0);
    u_long nb = 1;
    ioctlsocket(s, FIONBIO, &nb);
    connect(s, list->ai_addr, (int)list->ai_addrlen);
    freeaddrinfo(list);
    fd_set done, bad;
    FD_ZERO(&done); FD_SET(s, &done);
    FD_ZERO(&bad); FD_SET(s, &bad);
    struct timeval wait = {3, 0};
    if (select(0, NULL, &done, &bad, &wait) != 1 || !FD_ISSET(s, &done)) {
        closesocket(s);
        return INVALID_SOCKET;
    }
    nb = 0;
    ioctlsocket(s, FIONBIO, &nb);
    int on = 1, buffered = RATE / 20 * FRAME; /* 50 мс: больше не копим, иначе звук отстанет */
    DWORD limit = 3000;
    setsockopt(s, IPPROTO_TCP, TCP_NODELAY, (char *)&on, sizeof on);
    setsockopt(s, SOL_SOCKET, SO_SNDBUF, (char *)&buffered, sizeof buffered);
    setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, (char *)&limit, sizeof limit);
    return s;
}

static int send_all(SOCKET s, const char *data, int n) {
    while (n > 0) {
        int k = send(s, data, n, 0);
        if (k <= 0) return 0;
        data += k;
        n -= k;
    }
    return 1;
}

/* Кусок звука в куске HTTP. Пустой значит «я ещё здесь». */
static int send_packet(SOCKET s, const uint8_t *pcm, int bytes) {
    static char out[PACKET * 4 + 32];
    int n = snprintf(out, 16, "%X\r\n", bytes + 2);
    out[n++] = (char)(bytes & 255);
    out[n++] = (char)(bytes >> 8);
    if (bytes > 0) memcpy(out + n, pcm, (size_t)bytes);
    n += bytes;
    out[n++] = '\r';
    out[n++] = '\n';
    return send_all(s, out, n);
}

/* Колонка отвечает, только когда ей нечего больше слушать. */
static LONG refusal(SOCKET s) {
    char answer[512];
    int n = recv(s, answer, sizeof answer - 1, 0);
    if (n <= 0) return ST_CONNECTING;
    answer[n] = 0;
    note(answer);
    switch (n > 12 ? atoi(answer + 9) : 0) {
    case 401: case 403: return ST_KEY;
    case 409: return ST_BUSY;
    case 426: return ST_HTTPS;
    case 404: case 405: return ST_OLD;
    default: return ST_CONNECTING;
    }
}

static int answered(SOCKET s) {
    fd_set in;
    FD_ZERO(&in); FD_SET(s, &in);
    struct timeval none = {0, 0};
    return select(0, &in, NULL, NULL, &none) == 1;
}

static int ring_read(uint8_t *out, int max) {
    LONG tail = g_tail, have = (g_head - tail) & (RING - 1);
    if (have > RATE / 5 * FRAME) { /* отстали на 200 мс: старое уже не нужно */
        tail = (tail + have - KEEP_LATE) & (RING - 1);
        have = KEEP_LATE;
        note("late");
    }
    int n = have < max ? (int)have : max;
    for (int done = 0; done < n;) {
        int part = RING - (int)tail;
        if (part > n - done) part = n - done;
        memcpy(out + done, g_ring + tail, (size_t)part);
        done += part;
        tail = (tail + part) & (RING - 1);
    }
    InterlockedExchange(&g_tail, tail);
    return n;
}

static LONG talk(SOCKET s, const char *addr) {
    char head[700], computer[64] = "";
    DWORD size = sizeof computer;
    GetComputerNameA(computer, &size);
    int n = snprintf(head, sizeof head,
        "POST /api/sound/computer HTTP/1.1\r\nHost: %s:%d\r\nX-Jarvis: 1\r\nAuthorization: Bearer %s\r\nX-Computer: %s\r\n"
        "Content-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n", addr, g_port, g_key, computer);
    if (!send_all(s, head, n) || !send_packet(s, NULL, 0)) return ST_CONNECTING;
    static uint8_t pcm[PACKET * 2];
    DWORD beat = GetTickCount(), sound = 0;
    set_state(g_paused ? ST_PAUSED : ST_IDLE);
    InterlockedExchange(&g_tail, g_head);
    while (!g_stop) {
        DWORD got = WaitForSingleObject(g_more, 250), now = GetTickCount();
        if (answered(s)) return refusal(s);
        if (g_paused) {
            InterlockedExchange(&g_tail, g_head);
            set_state(ST_PAUSED);
        } else if (got == WAIT_OBJECT_0) {
            if (g_state != ST_PLAYING) {
                set_state(ST_PLAYING);
                if (!g_both) mute_computer(1);
            }
            for (int k; (k = ring_read(pcm, sizeof pcm)) > 0;) {
                if (!send_packet(s, pcm, k)) return ST_CONNECTING;
                if (k < (int)sizeof pcm) break;
            }
            beat = sound = now;
        } else if (g_state != ST_IDLE && now - sound > 1000) {
            set_state(ST_IDLE);
        }
        if (now - beat > BEAT_MS) {
            if (!send_packet(s, NULL, 0)) return ST_CONNECTING;
            beat = now;
        }
    }
    return ST_CONNECTING;
}

static DWORD WINAPI network_thread(void *arg) {
    (void)arg;
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    DWORD task = 0;
    AvSetMmThreadCharacteristicsW(L"Audio", &task);
    for (int turn = 0; !g_stop; turn++) {
        const char *addr = (turn & 1) ? g_local : g_host;
        SOCKET s = dial(addr);
        LONG next = ST_CONNECTING;
        if (s != INVALID_SOCKET) {
            note("connected");
            next = talk(s, addr);
            closesocket(s);
            turn--; /* следующим снова пробуем тот же адрес */
        }
        mute_computer(0);
        set_state(next);
        /* Отказали: сами не лезем, ждём «Подключить снова» из меню. */
        while (!g_stop && g_state >= ST_BUSY) Sleep(200);
        if (next < ST_BUSY) Sleep(1000);
    }
    return 0;
}

/* ---- Значок у часов ---- */

enum { M_RETRY = 1, M_PAUSE, M_BOTH, M_AUTO, M_EXIT };
#define TRAY_MSG (WM_APP + 2)
static NOTIFYICONDATAW g_tray;
static const wchar_t *REG_RUN = L"Software\\Microsoft\\Windows\\CurrentVersion\\Run";
static const wchar_t *RUN_NAME = L"YaJarvis звук";

static void status_text(wchar_t *out, size_t n) {
    static const wchar_t *text[] = {
        L"%ls: ищу в сети", L"%ls: на связи, звука нет", L"Звук идёт на %ls", L"%ls: пауза",
        L"%ls играет с другого компьютера", L"%ls: ключ сброшен, скачайте программу заново",
        L"%ls: в панели включено «только HTTPS»", L"%ls: обновите YaJarvis на колонке"};
    _snwprintf(out, n, text[g_state], g_name);
    out[n - 1] = 0;
}

static HICON tray_icon(int bright) {
    /* Динамик рисуем сами: круг с диффузором, пока звук идёт — цветной. */
    enum { S = 32 };
    static uint32_t px[S * S];
    for (int y = 0; y < S; y++)
        for (int x = 0; x < S; x++) {
            int dx = 2 * x - S + 1, dy = 2 * y - S + 1, d = dx * dx + dy * dy;
            uint32_t c = 0;
            if (d < 30 * 30) c = bright ? 0xFFFFB347 : 0xFF9A9A9A;
            if (d < 21 * 21) c = 0xFF202020;
            if (d < 10 * 10) c = bright ? 0xFFFFB347 : 0xFF9A9A9A;
            px[y * S + x] = c;
        }
    ICONINFO info = {TRUE, 0, 0, NULL, NULL};
    static uint8_t mask[S * S / 8];
    info.hbmColor = CreateBitmap(S, S, 1, 32, px);
    info.hbmMask = CreateBitmap(S, S, 1, 1, mask);
    HICON icon = CreateIconIndirect(&info);
    DeleteObject(info.hbmColor);
    DeleteObject(info.hbmMask);
    return icon;
}

static void refresh_tray(int balloon) {
    static HICON on, off;
    if (!on) { on = tray_icon(1); off = tray_icon(0); }
    g_tray.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | (balloon ? NIF_INFO : 0);
    g_tray.hIcon = g_state == ST_PLAYING ? on : off;
    status_text(g_tray.szTip, sizeof g_tray.szTip / sizeof *g_tray.szTip);
    if (balloon) {
        lstrcpynW(g_tray.szInfoTitle, L"YaJarvis", 64);
        lstrcpynW(g_tray.szInfo, g_tray.szTip, 256);
        g_tray.dwInfoFlags = NIIF_NONE | NIIF_NOSOUND;
    }
    Shell_NotifyIconW(NIM_MODIFY, &g_tray);
}

static int autostart(void) { return !RegGetValueW(HKEY_CURRENT_USER, REG_RUN, RUN_NAME, RRF_RT_REG_SZ, NULL, NULL, NULL); }

static void set_autostart(int on) {
    if (!on) {
        RegDeleteKeyValueW(HKEY_CURRENT_USER, REG_RUN, RUN_NAME);
        return;
    }
    wchar_t self[MAX_PATH], line[MAX_PATH + 4];
    GetModuleFileNameW(NULL, self, MAX_PATH);
    int n = _snwprintf(line, MAX_PATH + 4, L"\"%ls\"", self);
    RegSetKeyValueW(HKEY_CURRENT_USER, REG_RUN, RUN_NAME, REG_SZ, line, (DWORD)(n + 1) * sizeof *line);
}

static void menu(HWND wnd) {
    wchar_t status[160];
    status_text(status, 160);
    HMENU m = CreatePopupMenu();
    AppendMenuW(m, MF_STRING | MF_DISABLED, 0, status);
    AppendMenuW(m, MF_SEPARATOR, 0, NULL);
    if (g_state >= ST_BUSY) AppendMenuW(m, MF_STRING, M_RETRY, L"Подключить снова");
    AppendMenuW(m, MF_STRING | (g_paused ? MF_CHECKED : 0), M_PAUSE, L"Пауза");
    AppendMenuW(m, MF_STRING | (g_both ? MF_CHECKED : 0), M_BOTH, L"Звук и на компьютере");
    AppendMenuW(m, MF_STRING | (autostart() ? MF_CHECKED : 0), M_AUTO, L"Запускать вместе с Windows");
    AppendMenuW(m, MF_SEPARATOR, 0, NULL);
    AppendMenuW(m, MF_STRING, M_EXIT, L"Выход");
    POINT at;
    GetCursorPos(&at);
    SetForegroundWindow(wnd);
    int pick = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, wnd, NULL);
    DestroyMenu(m);
    switch (pick) {
    case M_RETRY: set_state(ST_CONNECTING); break;
    case M_PAUSE:
        InterlockedExchange(&g_paused, !g_paused);
        if (g_paused) mute_computer(0);
        SetEvent(g_more);
        break;
    case M_BOTH:
        InterlockedExchange(&g_both, !g_both);
        RegSetKeyValueW(HKEY_CURRENT_USER, REG_APP, L"Both", REG_DWORD, (const void *)&g_both, sizeof g_both);
        mute_computer(!g_both && g_state == ST_PLAYING);
        break;
    case M_AUTO: set_autostart(!autostart()); break;
    case M_EXIT: DestroyWindow(wnd); break;
    }
}

static LRESULT CALLBACK window(HWND wnd, UINT msg, WPARAM w, LPARAM l) {
    static UINT taskbar;
    static LONG told = -1;
    if (!taskbar) taskbar = RegisterWindowMessageW(L"TaskbarCreated");
    if (msg == taskbar) { Shell_NotifyIconW(NIM_ADD, &g_tray); refresh_tray(0); return 0; }
    switch (msg) {
    case WM_APP + 1: {
        /* Говорим один раз, что звук пошёл, и каждый раз, когда нужна помощь. */
        LONG now = g_state;
        int first = now == ST_PLAYING && told < 0, help = now >= ST_BUSY && told != now;
        if (first || help) told = now;
        refresh_tray(first || help);
        return 0;
    }
    case TRAY_MSG:
        if (LOWORD(l) == WM_RBUTTONUP || LOWORD(l) == WM_LBUTTONUP) menu(wnd);
        return 0;
    case WM_ENDSESSION:
        if (w) mute_computer(0);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(0);
        return 0;
    }
    return DefWindowProcW(wnd, msg, w, l);
}

/* ---- Настройки из хвоста файла ---- */

static int field(const char *json, const char *name, char *out, size_t max) {
    char want[24];
    snprintf(want, sizeof want, "\"%s\":", name);
    const char *at = strstr(json, want);
    if (!at) return 0;
    at += strlen(want);
    int quoted = *at == '"';
    if (quoted) at++;
    size_t n = 0;
    for (; *at && n + 1 < max && (quoted ? *at != '"' : (*at >= '0' && *at <= '9')); at++) {
        if (*at == '\\' && at[1]) at++;
        out[n++] = *at;
    }
    out[n] = 0;
    return n > 0;
}

static int load_tail(void) {
    wchar_t self[MAX_PATH];
    static char json[2048];
    uint8_t end[12];
    DWORD got = 0;
    uint32_t len = 0;
    GetModuleFileNameW(NULL, self, MAX_PATH);
    HANDLE f = CreateFileW(self, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING, 0, NULL);
    if (f == INVALID_HANDLE_VALUE) return 0;
    SetFilePointer(f, -12, NULL, FILE_END);
    int ok = ReadFile(f, end, 12, &got, NULL) && got == 12 && !memcmp(end + 4, "YJSOUND1", 8);
    if (ok) {
        memcpy(&len, end, 4);
        ok = len < sizeof json && SetFilePointer(f, -12 - (LONG)len, NULL, FILE_END) != INVALID_SET_FILE_POINTER &&
             ReadFile(f, json, len, &got, NULL) && got == len;
    }
    CloseHandle(f);
    if (!ok) return 0;
    char port[8], name[200];
    if (field(json, "port", port, sizeof port)) g_port = atoi(port);
    if (field(json, "name", name, sizeof name)) MultiByteToWideChar(CP_UTF8, 0, name, -1, g_name, 96);
    field(json, "local", g_local, sizeof g_local);
    return field(json, "host", g_host, sizeof g_host) && field(json, "key", g_key, sizeof g_key);
}

static void ascii(char *out, size_t max, const wchar_t *in) { WideCharToMultiByte(CP_UTF8, 0, in, -1, out, (int)max, NULL, NULL); }

int WINAPI wWinMain(HINSTANCE inst, HINSTANCE prev, wchar_t *line, int show) {
    (void)prev; (void)line; (void)show;
    int ok = load_tail(), argc = 0, seconds = 0;
    wchar_t **argv = CommandLineToArgvW(GetCommandLineW(), &argc);
    /* Для проверки: --host IP --port N --key K --both --seconds N */
    for (int i = 1; i < argc; i++) {
        if (!wcscmp(argv[i], L"--both")) g_both = g_console = 1;
        else if (i + 1 < argc && !wcscmp(argv[i], L"--host")) ascii(g_host, sizeof g_host, argv[++i]);
        else if (i + 1 < argc && !wcscmp(argv[i], L"--key")) ascii(g_key, sizeof g_key, argv[++i]);
        else if (i + 1 < argc && !wcscmp(argv[i], L"--port")) g_port = _wtoi(argv[++i]);
        else if (i + 1 < argc && !wcscmp(argv[i], L"--seconds")) seconds = _wtoi(argv[++i]);
    }
    if (!ok && !(g_host[0] && g_key[0])) {
        MessageBoxW(NULL, L"В этом файле нет адреса колонки. Скачайте программу из панели YaJarvis.", L"YaJarvis", MB_OK);
        return 1;
    }
    InitializeCriticalSection(&g_mute_lock);
    HANDLE one = CreateMutexW(NULL, TRUE, L"Local\\YaJarvisSound");
    if (GetLastError() == ERROR_ALREADY_EXISTS) {
        /* Скачали заново (новый ключ, другая колонка) и запустили: прежняя уступает. */
        HWND old = FindWindowW(L"YaJarvisSound", NULL);
        if (old) PostMessageW(old, WM_CLOSE, 0, 0);
        if (WaitForSingleObject(one, 5000) == WAIT_TIMEOUT) return 0;
    }
    WSADATA wsa;
    WSAStartup(MAKEWORD(2, 2), &wsa);
    CoInitializeEx(NULL, COINIT_MULTITHREADED);
    SetUnhandledExceptionFilter(on_crash);
    heal_mute();
    if (!g_console) {
        DWORD both = 0, size = sizeof both;
        RegGetValueW(HKEY_CURRENT_USER, REG_APP, L"Both", RRF_RT_REG_DWORD, NULL, &both, &size);
        g_both = (LONG)both;
    }
    g_more = CreateEventW(NULL, FALSE, FALSE, NULL);

    WNDCLASSW cls = {0};
    cls.lpfnWndProc = window;
    cls.hInstance = inst;
    cls.lpszClassName = L"YaJarvisSound";
    RegisterClassW(&cls);
    g_wnd = CreateWindowExW(0, cls.lpszClassName, L"YaJarvis", 0, 0, 0, 0, 0, NULL, NULL, inst, NULL);
    g_tray.cbSize = sizeof g_tray;
    g_tray.hWnd = g_wnd;
    g_tray.uID = 1;
    g_tray.uCallbackMessage = TRAY_MSG;
    g_tray.uFlags = NIF_MESSAGE;
    Shell_NotifyIconW(NIM_ADD, &g_tray);
    refresh_tray(0);

    HANDLE threads[2] = {CreateThread(NULL, 0, capture_thread, NULL, 0, NULL), CreateThread(NULL, 0, network_thread, NULL, 0, NULL)};
    if (seconds) SetTimer(g_wnd, 1, (UINT)seconds * 1000, NULL);
    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        if (msg.message == WM_TIMER && msg.hwnd == g_wnd) DestroyWindow(g_wnd);
        else DispatchMessageW(&msg);
    }
    InterlockedExchange(&g_stop, 1);
    mute_computer(0);
    Shell_NotifyIconW(NIM_DELETE, &g_tray);
    SetEvent(g_more);
    WaitForMultipleObjects(2, threads, TRUE, 4000);
    mute_computer(0);
    return 0;
}
