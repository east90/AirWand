/*
 * airwand_hogp_tap.c — Minimal, zero-dependency x64 HOGP report tap for WUDFHost.exe
 *
 * Hooks HogpGattAdapter::OnReportValueChanged in microsoft.bluetooth.profiles.hidovergatt.dll
 * ONLY after verifying:
 *   1. Exact 19-byte position-independent prologue at module_base + rva
 *   2. Exact 6-byte remote Bluetooth MAC match (forward or reversed) at adapter + addr_off
 *   3. Live lease heartbeat from AirWand.exe (auto-disarms after 6s if AirWand exits)
 *
 * Sends raw report bytes non-blockingly over loopback UDP to AirWand.exe and zeroes
 * the HOGP buffer in-place so Windows does not double-fire native HID actions.
 */

#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <stdint.h>
#include <string.h>
#include <stdlib.h>

typedef int32_t (__stdcall *OnReportFn)(void *adapter, void *sender, void *ibuf);
typedef int32_t (__stdcall *QiFn)(void *self, const uint8_t *iid, void **out);
typedef uint32_t (__stdcall *ReleaseFn)(void *self);
typedef int32_t (__stdcall *GetLengthFn)(void *self, uint32_t *out_len);
typedef int32_t (__stdcall *GetBufferFn)(void *self, uint8_t **out_ptr);

/* IID_IBufferByteAccess = {905a0fef-bc53-11df-8c49-001e4fc686da} */
static const uint8_t IID_IBUFFER_BYTE_ACCESS[16] = {
    0xef, 0x0f, 0x5a, 0x90, 0x53, 0xbc, 0xdf, 0x11,
    0x8c, 0x49, 0x00, 0x1e, 0x4f, 0xc6, 0x86, 0xda
};

/* Exact verified 19-byte prologue for Windows 11 10.0.26100.9818 hidovergatt.dll + 0x18DAC */
static const uint8_t EXPECTED_PROLOGUE[19] = {
    0x40, 0x53, 0x56, 0x57,
    0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57,
    0x48, 0x81, 0xec, 0xe0, 0x00, 0x00, 0x00
};

static volatile LONG g_hook_installed = 0;
static volatile ULONGLONG g_lease_deadline_ms = 0;
static OnReportFn g_trampoline = NULL;
static uint32_t g_addr_offset = 8;
static uint8_t g_target_mac_fwd[6] = {0};
static uint8_t g_target_mac_rev[6] = {0};
static volatile LONG g_has_mac = 0;

static SOCKET g_udp_sock = INVALID_SOCKET;
static struct sockaddr_in g_dest_addr;
static uint16_t g_ctrl_port = 47546;
static uint16_t g_report_port = 47545;
static HMODULE g_self_module = NULL;

static int parse_hex_byte(const char *s, uint8_t *out) {
    uint8_t v = 0;
    for (int i = 0; i < 2; i++) {
        char c = s[i];
        v <<= 4;
        if (c >= '0' && c <= '9') v |= (uint8_t)(c - '0');
        else if (c >= 'a' && c <= 'f') v |= (uint8_t)(c - 'a' + 10);
        else if (c >= 'A' && c <= 'F') v |= (uint8_t)(c - 'A' + 10);
        else return 0;
    }
    *out = v;
    return 1;
}

static int parse_mac12(const char *s, uint8_t fwd[6], uint8_t rev[6]) {
    for (int i = 0; i < 6; i++) {
        if (!parse_hex_byte(s + i * 2, &fwd[i])) return 0;
        rev[5 - i] = fwd[i];
    }
    return 1;
}

static void send_udp_packet(const uint8_t *data, int len) {
    if (g_udp_sock == INVALID_SOCKET || len <= 0 || len > 128) return;
    sendto(g_udp_sock, (const char *)data, len, 0,
           (const struct sockaddr *)&g_dest_addr, sizeof(g_dest_addr));
}

/* Status packet: [0xFE, code, extra0, extra1] */
static void send_status(uint8_t code, uint8_t e0, uint8_t e1) {
    uint8_t pkt[4] = { 0xFE, code, e0, e1 };
    send_udp_packet(pkt, 4);
}

static int32_t __stdcall detour_on_report(void *adapter, void *sender, void *ibuf) {
    if (adapter && ibuf && g_has_mac) {
        ULONGLONG now = GetTickCount64();
        if (now < g_lease_deadline_ms) {
            const uint8_t *mac_ptr = ((const uint8_t *)adapter) + g_addr_offset;
            if (memcmp(mac_ptr, g_target_mac_fwd, 6) == 0 ||
                memcmp(mac_ptr, g_target_mac_rev, 6) == 0) {
                void **vtbl = *(void ***)ibuf;
                if (vtbl) {
                    GetLengthFn get_len = (GetLengthFn)vtbl[7];
                    uint32_t len = 0;
                    if (get_len && get_len(ibuf, &len) == 0 && len >= 1 && len <= 64) {
                        QiFn qi = (QiFn)vtbl[0];
                        void *access = NULL;
                        if (qi && qi(ibuf, IID_IBUFFER_BYTE_ACCESS, &access) == 0 && access) {
                            void **avtbl = *(void ***)access;
                            if (avtbl) {
                                GetBufferFn get_buf = (GetBufferFn)avtbl[3];
                                uint8_t *ptr = NULL;
                                if (get_buf && get_buf(access, &ptr) == 0 && ptr) {
                                    /* Packet format: [0xA5, len, raw_bytes...] */
                                    uint8_t pkt[66];
                                    pkt[0] = 0xA5;
                                    pkt[1] = (uint8_t)len;
                                    memcpy(pkt + 2, ptr, len);
                                    send_udp_packet(pkt, (int)(len + 2));

                                    /* Zero in-place so Windows doesn't double-fire native HID actions */
                                    memset(ptr, 0, len);
                                }
                                ReleaseFn rel = (ReleaseFn)avtbl[2];
                                if (rel) rel(access);
                            }
                        }
                    }
                }
            }
        }
    }
    return g_trampoline(adapter, sender, ibuf);
}

static int install_hook(uint32_t rva) {
    if (InterlockedCompareExchange(&g_hook_installed, 1, 0) != 0) {
        return 1; /* already installed */
    }
    HMODULE mod = GetModuleHandleW(L"microsoft.bluetooth.profiles.hidovergatt.dll");
    if (!mod) {
        InterlockedExchange(&g_hook_installed, 0);
        send_status(0x10, 0, 0); /* module missing */
        return 0;
    }

    uint8_t *target = ((uint8_t *)mod) + rva;
    if (memcmp(target, EXPECTED_PROLOGUE, sizeof(EXPECTED_PROLOGUE)) != 0) {
        InterlockedExchange(&g_hook_installed, 0);
        send_status(0x11, target[0], target[1]); /* prologue mismatch */
        return 0;
    }

    uint8_t *tramp = (uint8_t *)VirtualAlloc(NULL, 64, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
    if (!tramp) {
        InterlockedExchange(&g_hook_installed, 0);
        send_status(0x12, 0, 0);
        return 0;
    }

    /* Trampoline: 19 original prologue bytes + FF 25 00 00 00 00 <target + 19> */
    memcpy(tramp, target, 19);
    tramp[19] = 0xFF;
    tramp[20] = 0x25;
    tramp[21] = 0x00;
    tramp[22] = 0x00;
    tramp[23] = 0x00;
    tramp[24] = 0x00;
    uint64_t resume_addr = (uint64_t)(uintptr_t)(target + 19);
    memcpy(tramp + 25, &resume_addr, 8);
    FlushInstructionCache(GetCurrentProcess(), tramp, 33);
    g_trampoline = (OnReportFn)(void *)tramp;

    /* Patch target: FF 25 00 00 00 00 <detour_on_report> + 5x NOP */
    uint8_t patch[19];
    patch[0] = 0xFF;
    patch[1] = 0x25;
    patch[2] = 0x00;
    patch[3] = 0x00;
    patch[4] = 0x00;
    patch[5] = 0x00;
    uint64_t detour_addr = (uint64_t)(uintptr_t)&detour_on_report;
    memcpy(patch + 6, &detour_addr, 8);
    for (int i = 14; i < 19; i++) patch[i] = 0x90;

    DWORD old_prot = 0;
    if (!VirtualProtect(target, 19, PAGE_EXECUTE_READWRITE, &old_prot)) {
        InterlockedExchange(&g_hook_installed, 0);
        send_status(0x13, 0, 0);
        return 0;
    }
    memcpy(target, patch, 19);
    FlushInstructionCache(GetCurrentProcess(), target, 19);
    VirtualProtect(target, 19, old_prot, &old_prot);

    send_status(0x01, 0, 0); /* hook ready! */
    return 1;
}

static void load_config(uint32_t *out_rva) {
    *out_rva = 0x18DAC;
    WCHAR path[MAX_PATH];
    DWORD n = GetModuleFileNameW(g_self_module, path, MAX_PATH);
    if (n == 0 || n >= MAX_PATH - 16) return;
    /* Replace .dll with .cfg */
    WCHAR *dot = wcsrchr(path, L'.');
    if (dot) wcscpy(dot, L".cfg");
    else wcscat(path, L".cfg");

    HANDLE f = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                           NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
    if (f == INVALID_HANDLE_VALUE) return;
    char buf[512];
    DWORD read = 0;
    BOOL ok = ReadFile(f, buf, sizeof(buf) - 1, &read, NULL);
    CloseHandle(f);
    if (!ok || read == 0) return;
    buf[read] = '\0';

    char *line = buf;
    while (line && *line) {
        char *nl = strchr(line, '\n');
        if (nl) *nl = '\0';
        size_t l = strlen(line);
        while (l > 0 && (line[l - 1] == '\r' || line[l - 1] == ' ')) line[--l] = '\0';

        if (strncmp(line, "port=", 5) == 0) {
            g_report_port = (uint16_t)strtoul(line + 5, NULL, 10);
        } else if (strncmp(line, "ctrl_port=", 10) == 0) {
            g_ctrl_port = (uint16_t)strtoul(line + 10, NULL, 10);
        } else if (strncmp(line, "rva=", 4) == 0) {
            *out_rva = (uint32_t)strtoul(line + 4, NULL, 16);
        } else if (strncmp(line, "addr_off=", 9) == 0) {
            g_addr_offset = (uint32_t)strtoul(line + 9, NULL, 10);
        } else if (strncmp(line, "mac=", 4) == 0 && strlen(line + 4) >= 12) {
            if (parse_mac12(line + 4, g_target_mac_fwd, g_target_mac_rev)) {
                InterlockedExchange(&g_has_mac, 1);
            }
        }
        line = nl ? (nl + 1) : NULL;
    }
}

/* Control UDP thread: receives lease renewals ("PING:<mac12>" or "STOP") from AirWand.exe */
static DWORD WINAPI worker_thread(LPVOID param) {
    (void)param;
    WSADATA wsa;
    WSAStartup(MAKEWORD(2, 2), &wsa);

    uint32_t rva = 0x18DAC;
    load_config(&rva);

    g_udp_sock = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (g_udp_sock != INVALID_SOCKET) {
        u_long nonblock = 1;
        ioctlsocket(g_udp_sock, FIONBIO, &nonblock);
        memset(&g_dest_addr, 0, sizeof(g_dest_addr));
        g_dest_addr.sin_family = AF_INET;
        g_dest_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        g_dest_addr.sin_port = htons(g_report_port);
    }

    /* Initial 8s lease so reports work immediately after injection */
    g_lease_deadline_ms = GetTickCount64() + 8000;
    install_hook(rva);

    SOCKET ctrl = socket(AF_INET, SOCK_DGRAM, IPPROTO_UDP);
    if (ctrl != INVALID_SOCKET) {
        struct sockaddr_in bind_addr;
        memset(&bind_addr, 0, sizeof(bind_addr));
        bind_addr.sin_family = AF_INET;
        bind_addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        bind_addr.sin_port = htons(g_ctrl_port);
        if (bind(ctrl, (struct sockaddr *)&bind_addr, sizeof(bind_addr)) == 0) {
            char rbuf[128];
            while (1) {
                int r = recv(ctrl, rbuf, sizeof(rbuf) - 1, 0);
                if (r <= 0) {
                    Sleep(50);
                    continue;
                }
                rbuf[r] = '\0';
                if (strncmp(rbuf, "PING:", 5) == 0) {
                    if (r >= 17) {
                        if (parse_mac12(rbuf + 5, g_target_mac_fwd, g_target_mac_rev)) {
                            InterlockedExchange(&g_has_mac, 1);
                        }
                    }
                    g_lease_deadline_ms = GetTickCount64() + 6000;
                    send_status(0x02, (uint8_t)g_hook_installed, (uint8_t)g_has_mac); /* pong */
                } else if (strncmp(rbuf, "STOP", 4) == 0) {
                    g_lease_deadline_ms = 0;
                    send_status(0x03, 0, 0);
                }
            }
        }
        closesocket(ctrl);
    }
    return 0;
}

BOOL WINAPI DllMain(HINSTANCE hinst, DWORD reason, LPVOID reserved) {
    (void)reserved;
    if (reason == DLL_PROCESS_ATTACH) {
        g_self_module = hinst;
        DisableThreadLibraryCalls(hinst);
        HANDLE h = CreateThread(NULL, 0, worker_thread, NULL, 0, NULL);
        if (h) CloseHandle(h);
    }
    return TRUE;
}
