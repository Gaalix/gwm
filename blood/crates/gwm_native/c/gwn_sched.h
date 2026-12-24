#ifndef GWN_SCHED_H
#define GWN_SCHED_H

#include <stddef.h>
#include <stdint.h>

int32_t gwn_sched_pin_cpus(uint64_t cpu_mask);
uint64_t gwn_sched_get_cpus(void);
int32_t gwn_setenv_kv(const char *key, size_t key_len, const char *val, size_t val_len);
int32_t gwn_chmod_path(const char *path, size_t path_len, uint32_t mode);
int32_t gwn_execvp_nul(const char *argv_nul, size_t argv_len);

#endif
