#ifndef GWN_NVML_H
#define GWN_NVML_H

#include <stdint.h>

int32_t gwn_nvml_init(void);
void gwn_nvml_shutdown(void);
int32_t gwn_nvml_is_ready(void);
int32_t gwn_nvml_apply_game(int32_t gpc_offset_mhz, uint32_t power_limit_w,
                            uint32_t min_clock_mhz, uint32_t max_clock_mhz);
int32_t gwn_nvml_revert_desktop(void);
int32_t gwn_nvml_read_temp_c(void);
int32_t gwn_nvml_read_power_w(void);
int32_t gwn_nvml_read_clock_mhz(void);
int32_t gwn_nvml_read_mem_clock_mhz(void);
int32_t gwn_nvml_read_fan_pct(void);

#endif
