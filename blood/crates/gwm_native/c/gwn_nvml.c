#include "gwn_nvml.h"

#include <dlfcn.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef int nvmlReturn_t;
typedef void *nvmlDevice_t;

/* NVML ABI v1 structs matching CUDA 12.6 / 13.x / 14.x headers */
typedef struct {
    uint32_t version;
    uint32_t type;
    uint32_t pstate;
    int32_t clockOffsetMHz;
    int32_t minClockOffsetMHz;
    int32_t maxClockOffsetMHz;
} gwn_nvmlClockOffset_v1_t;

typedef struct {
    uint32_t version;
    uint32_t sensorType;
    int32_t temperature;
} gwn_nvmlTemperature_v1_t;

#define GWN_NVML_STRUCT_VER(sz, ver) ((uint32_t)((sz) | ((ver) << 24U)))
#define GWN_NVML_SUCCESS 0
#define GWN_NVML_ERROR_UNINITIALIZED 1
#define GWN_NVML_ERROR_GPU_IS_LOST 15
#define GWN_NVML_ERROR_RESET_REQUIRED 16
#define GWN_NVML_CLOCK_GRAPHICS 0U
#define GWN_NVML_CLOCK_MEM 2U
#define GWN_NVML_PSTATE_0 0U
#define GWN_NVML_TEMP_GPU 0U

typedef nvmlReturn_t (*fn_init_t)(void);
typedef nvmlReturn_t (*fn_shutdown_t)(void);
typedef nvmlReturn_t (*fn_get_handle_t)(uint32_t, nvmlDevice_t *);
typedef nvmlReturn_t (*fn_set_clock_offsets_t)(nvmlDevice_t, gwn_nvmlClockOffset_v1_t *);
typedef nvmlReturn_t (*fn_get_clock_offsets_t)(nvmlDevice_t, gwn_nvmlClockOffset_v1_t *);
typedef nvmlReturn_t (*fn_set_gpc_offset_legacy_t)(nvmlDevice_t, int32_t);
typedef nvmlReturn_t (*fn_set_locked_clocks_t)(nvmlDevice_t, uint32_t, uint32_t);
typedef nvmlReturn_t (*fn_reset_locked_clocks_t)(nvmlDevice_t);
typedef nvmlReturn_t (*fn_set_power_limit_t)(nvmlDevice_t, uint32_t);
typedef nvmlReturn_t (*fn_get_power_limit_t)(nvmlDevice_t, uint32_t *);
typedef nvmlReturn_t (*fn_get_default_power_limit_t)(nvmlDevice_t, uint32_t *);
typedef nvmlReturn_t (*fn_get_power_usage_t)(nvmlDevice_t, uint32_t *);
typedef nvmlReturn_t (*fn_get_temp_v_t)(nvmlDevice_t, gwn_nvmlTemperature_v1_t *);
typedef nvmlReturn_t (*fn_get_temp_legacy_t)(nvmlDevice_t, uint32_t, uint32_t *);
typedef nvmlReturn_t (*fn_get_clock_info_t)(nvmlDevice_t, uint32_t, uint32_t *);
typedef nvmlReturn_t (*fn_get_fan_speed_t)(nvmlDevice_t, uint32_t *);

static void *g_lib = NULL;
static nvmlDevice_t g_dev = NULL;
static int g_ready = 0;

static fn_init_t g_init = NULL;
static fn_shutdown_t g_shutdown = NULL;
static fn_get_handle_t g_get_handle = NULL;
static fn_set_clock_offsets_t g_set_clock_offsets = NULL;
static fn_get_clock_offsets_t g_get_clock_offsets = NULL;
static fn_set_gpc_offset_legacy_t g_set_gpc_legacy = NULL;
static fn_set_locked_clocks_t g_set_locked_clocks = NULL;
static fn_reset_locked_clocks_t g_reset_locked_clocks = NULL;
static fn_set_power_limit_t g_set_power_limit = NULL;
static fn_get_power_limit_t g_get_power_limit = NULL;
static fn_get_default_power_limit_t g_get_default_pl = NULL;
static fn_get_power_usage_t g_get_power_usage = NULL;
static fn_get_temp_v_t g_get_temp_v = NULL;
static fn_get_temp_legacy_t g_get_temp_legacy = NULL;
static fn_get_clock_info_t g_get_clock_info = NULL;
static fn_get_fan_speed_t g_get_fan_speed = NULL;

/* Baseline captured at init, restored on revert. */
static int g_have_power_base = 0;
static uint32_t g_base_power_mw = 0;
static int g_have_offset_base = 0;
static int32_t g_base_offset_mhz = 0;

/* Last state applied by us; avoids redundant NVML writes on 15s reconciles. */
static int g_cur_power_valid = 0;
static uint32_t g_cur_power_mw = 0;
static int g_cur_offset_valid = 0;
static int32_t g_cur_offset_mhz = 0;
static int g_clocks_active = 0;
static uint32_t g_cur_locked_min = 0;
static uint32_t g_cur_locked_max = 0;

static void zero_function_pointers(void) {
    g_init = NULL;
    g_shutdown = NULL;
    g_get_handle = NULL;
    g_set_clock_offsets = NULL;
    g_get_clock_offsets = NULL;
    g_set_gpc_legacy = NULL;
    g_set_locked_clocks = NULL;
    g_reset_locked_clocks = NULL;
    g_set_power_limit = NULL;
    g_get_power_limit = NULL;
    g_get_default_pl = NULL;
    g_get_power_usage = NULL;
    g_get_temp_v = NULL;
    g_get_temp_legacy = NULL;
    g_get_clock_info = NULL;
    g_get_fan_speed = NULL;
}

static void reset_runtime_state(void) {
    g_ready = 0;
    g_dev = NULL;
    g_have_power_base = 0;
    g_base_power_mw = 0;
    g_have_offset_base = 0;
    g_base_offset_mhz = 0;
    g_cur_power_valid = 0;
    g_cur_power_mw = 0;
    g_cur_offset_valid = 0;
    g_cur_offset_mhz = 0;
    g_clocks_active = 0;
    g_cur_locked_min = 0;
    g_cur_locked_max = 0;
}

static void unload_library(void) {
    if (g_lib != NULL) {
        dlclose(g_lib);
        g_lib = NULL;
    }
    zero_function_pointers();
}

static void load_sym(void *lib, const char *name, void *dst, size_t sz) {
    void *sym = dlsym(lib, name);
    memcpy(dst, &sym, sz);
}

static int is_fatal_nvml_error(nvmlReturn_t rc) {
    return rc == GWN_NVML_ERROR_UNINITIALIZED ||
           rc == GWN_NVML_ERROR_GPU_IS_LOST ||
           rc == GWN_NVML_ERROR_RESET_REQUIRED;
}

static int handle_fatal_nvml(nvmlReturn_t rc) {
    if (is_fatal_nvml_error(rc)) {
        gwn_nvml_shutdown();
        return 1;
    }
    return 0;
}

static int32_t set_p0_graphics_offset(int32_t mhz) {
    if (g_set_clock_offsets != NULL) {
        gwn_nvmlClockOffset_v1_t req;
        memset(&req, 0, sizeof(req));
        req.version = GWN_NVML_STRUCT_VER(sizeof(req), 1U);
        req.type = GWN_NVML_CLOCK_GRAPHICS;
        req.pstate = GWN_NVML_PSTATE_0;
        req.clockOffsetMHz = mhz;
        nvmlReturn_t rc = g_set_clock_offsets(g_dev, &req);
        if (rc == GWN_NVML_SUCCESS) {
            return 0;
        }
        if (handle_fatal_nvml(rc)) {
            return -5;
        }
    }
    if (g_set_gpc_legacy != NULL) {
        nvmlReturn_t rc = g_set_gpc_legacy(g_dev, mhz);
        if (rc == GWN_NVML_SUCCESS) {
            return 0;
        }
        if (handle_fatal_nvml(rc)) {
            return -5;
        }
        return -2;
    }
    return -1;
}

static int32_t apply_power_limit(uint32_t mw) {
    if (g_set_power_limit == NULL) {
        return -1;
    }
    nvmlReturn_t rc = g_set_power_limit(g_dev, mw);
    if (rc == GWN_NVML_SUCCESS) {
        return 0;
    }
    if (handle_fatal_nvml(rc)) {
        return -5;
    }
    return -3;
}

static int32_t apply_locked_clocks(uint32_t min_mhz, uint32_t max_mhz) {
    if (g_set_locked_clocks == NULL) {
        return -1;
    }
    nvmlReturn_t rc = g_set_locked_clocks(g_dev, min_mhz, max_mhz);
    if (rc == GWN_NVML_SUCCESS) {
        return 0;
    }
    if (handle_fatal_nvml(rc)) {
        return -5;
    }
    return -4;
}

static int32_t reset_locked_clocks(void) {
    if (g_reset_locked_clocks == NULL) {
        return -1;
    }
    nvmlReturn_t rc = g_reset_locked_clocks(g_dev);
    if (rc == GWN_NVML_SUCCESS) {
        return 0;
    }
    if (handle_fatal_nvml(rc)) {
        return -5;
    }
    return -4;
}

static void capture_baselines(void) {
    g_have_power_base = 0;
    g_base_power_mw = 0;
    g_have_offset_base = 0;
    g_base_offset_mhz = 0;
    g_cur_power_valid = 0;
    g_cur_power_mw = 0;
    g_cur_offset_valid = 0;
    g_cur_offset_mhz = 0;
    g_clocks_active = 0;
    g_cur_locked_min = 0;
    g_cur_locked_max = 0;

    if (g_get_power_limit != NULL) {
        uint32_t mw = 0;
        nvmlReturn_t rc = g_get_power_limit(g_dev, &mw);
        if (rc == GWN_NVML_SUCCESS && mw > 0) {
            g_base_power_mw = mw;
            g_have_power_base = 1;
        } else if (is_fatal_nvml_error(rc)) {
            gwn_nvml_shutdown();
            return;
        }
    }
    if (!g_have_power_base && g_get_default_pl != NULL) {
        uint32_t mw = 0;
        nvmlReturn_t rc = g_get_default_pl(g_dev, &mw);
        if (rc == GWN_NVML_SUCCESS && mw > 0) {
            g_base_power_mw = mw;
            g_have_power_base = 1;
        } else if (is_fatal_nvml_error(rc)) {
            gwn_nvml_shutdown();
            return;
        }
    }
    if (g_have_power_base) {
        g_cur_power_valid = 1;
        g_cur_power_mw = g_base_power_mw;
    }

    if (g_get_clock_offsets != NULL) {
        gwn_nvmlClockOffset_v1_t off;
        memset(&off, 0, sizeof(off));
        off.version = GWN_NVML_STRUCT_VER(sizeof(off), 1U);
        off.type = GWN_NVML_CLOCK_GRAPHICS;
        off.pstate = GWN_NVML_PSTATE_0;
        nvmlReturn_t rc = g_get_clock_offsets(g_dev, &off);
        if (rc == GWN_NVML_SUCCESS) {
            g_base_offset_mhz = off.clockOffsetMHz;
            g_have_offset_base = 1;
        } else if (is_fatal_nvml_error(rc)) {
            gwn_nvml_shutdown();
            return;
        }
    }
    if (!g_have_offset_base) {
        g_base_offset_mhz = 0;
        g_have_offset_base = 1;
    }
    g_cur_offset_mhz = g_base_offset_mhz;
    g_cur_offset_valid = 1;
}

int32_t gwn_nvml_init(void) {
    if (g_ready) {
        return 0;
    }
    if (g_lib != NULL) {
        unload_library();
    }
    reset_runtime_state();
    zero_function_pointers();

    g_lib = dlopen("libnvidia-ml.so.1", RTLD_NOW | RTLD_LOCAL);
    if (g_lib == NULL) {
        return -1;
    }

    load_sym(g_lib, "nvmlInit_v2", &g_init, sizeof(g_init));
    load_sym(g_lib, "nvmlShutdown", &g_shutdown, sizeof(g_shutdown));
    load_sym(g_lib, "nvmlDeviceGetHandleByIndex_v2", &g_get_handle, sizeof(g_get_handle));
    load_sym(g_lib, "nvmlDeviceSetClockOffsets", &g_set_clock_offsets, sizeof(g_set_clock_offsets));
    load_sym(g_lib, "nvmlDeviceGetClockOffsets", &g_get_clock_offsets, sizeof(g_get_clock_offsets));
    load_sym(g_lib, "nvmlDeviceSetGpcClkVfOffset", &g_set_gpc_legacy, sizeof(g_set_gpc_legacy));
    load_sym(g_lib, "nvmlDeviceSetGpuLockedClocks", &g_set_locked_clocks, sizeof(g_set_locked_clocks));
    load_sym(g_lib, "nvmlDeviceResetGpuLockedClocks", &g_reset_locked_clocks, sizeof(g_reset_locked_clocks));
    load_sym(g_lib, "nvmlDeviceSetPowerManagementLimit", &g_set_power_limit, sizeof(g_set_power_limit));
    load_sym(g_lib, "nvmlDeviceGetPowerManagementLimit", &g_get_power_limit, sizeof(g_get_power_limit));
    load_sym(g_lib, "nvmlDeviceGetPowerManagementDefaultLimit", &g_get_default_pl, sizeof(g_get_default_pl));
    load_sym(g_lib, "nvmlDeviceGetPowerUsage", &g_get_power_usage, sizeof(g_get_power_usage));
    load_sym(g_lib, "nvmlDeviceGetTemperatureV", &g_get_temp_v, sizeof(g_get_temp_v));
    load_sym(g_lib, "nvmlDeviceGetTemperature", &g_get_temp_legacy, sizeof(g_get_temp_legacy));
    load_sym(g_lib, "nvmlDeviceGetClockInfo", &g_get_clock_info, sizeof(g_get_clock_info));
    load_sym(g_lib, "nvmlDeviceGetFanSpeed", &g_get_fan_speed, sizeof(g_get_fan_speed));

    if (g_init == NULL || g_get_handle == NULL) {
        unload_library();
        return -2;
    }
    nvmlReturn_t rc = g_init();
    if (rc != GWN_NVML_SUCCESS) {
        unload_library();
        return -3;
    }
    rc = g_get_handle(0, &g_dev);
    if (rc != GWN_NVML_SUCCESS) {
        if (g_shutdown != NULL) {
            g_shutdown();
        }
        g_dev = NULL;
        unload_library();
        return -4;
    }
    g_ready = 1;
    capture_baselines();
    if (!g_ready) {
        unload_library();
        return -5;
    }
    return 0;
}

void gwn_nvml_shutdown(void) {
    if (g_ready && g_shutdown != NULL) {
        g_shutdown();
    }
    reset_runtime_state();
    unload_library();
}

int32_t gwn_nvml_is_ready(void) {
    return g_ready ? 1 : 0;
}

int32_t gwn_nvml_apply_game(int32_t gpc_offset_mhz, uint32_t power_limit_w,
                            uint32_t min_clock_mhz, uint32_t max_clock_mhz) {
    if (!g_ready) {
        return -1;
    }
    int32_t rc = 0;

    int32_t desired_offset = (gpc_offset_mhz != 0) ? gpc_offset_mhz : g_base_offset_mhz;
    if (!g_cur_offset_valid || desired_offset != g_cur_offset_mhz) {
        int32_t off_rc = set_p0_graphics_offset(desired_offset);
        if (!g_ready) {
            return off_rc;
        }
        if (off_rc != 0) {
            if (rc == 0) {
                rc = off_rc;
            }
        } else {
            g_cur_offset_mhz = desired_offset;
            g_cur_offset_valid = 1;
        }
    }

    uint32_t desired_power_mw = 0;
    int have_desired_power = 0;
    if (power_limit_w > 0) {
        if (power_limit_w <= UINT32_MAX / 1000U) {
            desired_power_mw = power_limit_w * 1000U;
            have_desired_power = 1;
        } else if (rc == 0) {
            rc = -3;
        }
    } else if (g_have_power_base) {
        desired_power_mw = g_base_power_mw;
        have_desired_power = 1;
    }
    if (have_desired_power) {
        if (g_set_power_limit == NULL) {
            if (power_limit_w > 0 && rc == 0) {
                rc = -3;
            }
        } else if (!g_cur_power_valid || desired_power_mw != g_cur_power_mw) {
            int32_t p_rc = apply_power_limit(desired_power_mw);
            if (!g_ready) {
                return p_rc;
            }
            if (p_rc != 0) {
                if (rc == 0) {
                    rc = p_rc;
                }
            } else {
                g_cur_power_mw = desired_power_mw;
                g_cur_power_valid = 1;
            }
        }
    }

    int clocks_requested = (max_clock_mhz > 0 && min_clock_mhz <= max_clock_mhz);
    if (clocks_requested) {
        if (g_set_locked_clocks == NULL) {
            if (rc == 0) {
                rc = -4;
            }
        } else if (!g_clocks_active || g_cur_locked_min != min_clock_mhz || g_cur_locked_max != max_clock_mhz) {
            int32_t c_rc = apply_locked_clocks(min_clock_mhz, max_clock_mhz);
            if (!g_ready) {
                return c_rc;
            }
            if (c_rc != 0) {
                if (rc == 0) {
                    rc = c_rc;
                }
            } else {
                g_clocks_active = 1;
                g_cur_locked_min = min_clock_mhz;
                g_cur_locked_max = max_clock_mhz;
            }
        }
    } else if (max_clock_mhz > 0) {
        if (rc == 0) {
            rc = -4;
        }
    } else if (g_clocks_active) {
        int32_t r_rc = reset_locked_clocks();
        if (!g_ready) {
            return r_rc;
        }
        if (r_rc != 0) {
            if (rc == 0) {
                rc = r_rc;
            }
        } else {
            g_clocks_active = 0;
            g_cur_locked_min = 0;
            g_cur_locked_max = 0;
        }
    }
    return rc;
}

int32_t gwn_nvml_revert_desktop(void) {
    if (!g_ready) {
        return -1;
    }
    int32_t rc = 0;

    if (!g_cur_offset_valid || g_cur_offset_mhz != g_base_offset_mhz) {
        int32_t off_rc = set_p0_graphics_offset(g_base_offset_mhz);
        if (!g_ready) {
            return off_rc;
        }
        if (off_rc != 0) {
            if (rc == 0) {
                rc = off_rc;
            }
        } else {
            g_cur_offset_mhz = g_base_offset_mhz;
            g_cur_offset_valid = 1;
        }
    }

    if (g_clocks_active) {
        int32_t r_rc = reset_locked_clocks();
        if (!g_ready) {
            return r_rc;
        }
        if (r_rc != 0) {
            if (rc == 0) {
                rc = r_rc;
            }
        } else {
            g_clocks_active = 0;
            g_cur_locked_min = 0;
            g_cur_locked_max = 0;
        }
    }

    uint32_t restore_power_mw = 0;
    int have_restore_power = 0;
    if (g_have_power_base) {
        restore_power_mw = g_base_power_mw;
        have_restore_power = 1;
    } else if (g_get_default_pl != NULL) {
        uint32_t mw = 0;
        nvmlReturn_t qrc = g_get_default_pl(g_dev, &mw);
        if (qrc == GWN_NVML_SUCCESS && mw > 0) {
            restore_power_mw = mw;
            have_restore_power = 1;
        } else if (is_fatal_nvml_error(qrc)) {
            gwn_nvml_shutdown();
            return -5;
        }
    }
    if (have_restore_power && g_set_power_limit != NULL &&
        (!g_cur_power_valid || g_cur_power_mw != restore_power_mw)) {
        int32_t p_rc = apply_power_limit(restore_power_mw);
        if (!g_ready) {
            return p_rc;
        }
        if (p_rc != 0) {
            if (rc == 0) {
                rc = p_rc;
            }
        } else {
            g_cur_power_mw = restore_power_mw;
            g_cur_power_valid = 1;
        }
    }
    return rc;
}

int32_t gwn_nvml_read_temp_c(void) {
    if (!g_ready) {
        return -1;
    }
    if (g_get_temp_v != NULL) {
        gwn_nvmlTemperature_v1_t t;
        memset(&t, 0, sizeof(t));
        t.version = GWN_NVML_STRUCT_VER(sizeof(t), 1U);
        t.sensorType = GWN_NVML_TEMP_GPU;
        nvmlReturn_t rc = g_get_temp_v(g_dev, &t);
        if (rc == GWN_NVML_SUCCESS) {
            return t.temperature;
        }
        if (handle_fatal_nvml(rc)) {
            return -1;
        }
    }
    if (g_get_temp_legacy != NULL) {
        uint32_t temp = 0;
        nvmlReturn_t rc = g_get_temp_legacy(g_dev, GWN_NVML_TEMP_GPU, &temp);
        if (rc == GWN_NVML_SUCCESS) {
            return (int32_t)temp;
        }
        if (handle_fatal_nvml(rc)) {
            return -1;
        }
    }
    return -1;
}

int32_t gwn_nvml_read_power_w(void) {
    if (!g_ready || g_get_power_usage == NULL) {
        return -1;
    }
    uint32_t mw = 0;
    nvmlReturn_t rc = g_get_power_usage(g_dev, &mw);
    if (rc != GWN_NVML_SUCCESS) {
        handle_fatal_nvml(rc);
        return -1;
    }
    return (int32_t)(mw / 1000U);
}

static int32_t read_clock_info_mhz(uint32_t clock_type) {
    if (!g_ready || g_get_clock_info == NULL) {
        return -1;
    }
    uint32_t mhz = 0;
    nvmlReturn_t rc = g_get_clock_info(g_dev, clock_type, &mhz);
    if (rc != GWN_NVML_SUCCESS) {
        handle_fatal_nvml(rc);
        return -1;
    }
    return (int32_t)mhz;
}

int32_t gwn_nvml_read_clock_mhz(void) {
    return read_clock_info_mhz(GWN_NVML_CLOCK_GRAPHICS);
}

int32_t gwn_nvml_read_mem_clock_mhz(void) {
    return read_clock_info_mhz(GWN_NVML_CLOCK_MEM);
}

int32_t gwn_nvml_read_fan_pct(void) {
    if (!g_ready || g_get_fan_speed == NULL) {
        return -1;
    }
    uint32_t pct = 0;
    nvmlReturn_t rc = g_get_fan_speed(g_dev, &pct);
    if (rc != GWN_NVML_SUCCESS) {
        handle_fatal_nvml(rc);
        return -1;
    }
    return (int32_t)pct;
}
