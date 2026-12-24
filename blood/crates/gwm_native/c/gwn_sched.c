#include "gwn_sched.h"

#include <errno.h>
#include <sched.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int32_t gwn_sched_pin_cpus(uint64_t cpu_mask) {
    if (cpu_mask == 0) {
        return -EINVAL;
    }
    cpu_set_t set;
    CPU_ZERO(&set);
    for (int cpu = 0; cpu < 64; cpu++) {
        if ((cpu_mask & (UINT64_C(1) << cpu)) != 0) {
            CPU_SET(cpu, &set);
        }
    }
    if (sched_setaffinity(0, sizeof(set), &set) != 0) {
        return -errno;
    }
    return 0;
}

uint64_t gwn_sched_get_cpus(void) {
    cpu_set_t set;
    CPU_ZERO(&set);
    if (sched_getaffinity(0, sizeof(set), &set) != 0) {
        return 0;
    }
    uint64_t mask = 0;
    for (int cpu = 0; cpu < 64; cpu++) {
        if (CPU_ISSET(cpu, &set)) {
            mask |= (UINT64_C(1) << cpu);
        }
    }
    return mask;
}

int32_t gwn_setenv_kv(const char *key, size_t key_len, const char *val, size_t val_len) {
    if (key == NULL || key_len == 0) {
        return -EINVAL;
    }
    if (val == NULL && val_len > 0) {
        return -EINVAL;
    }
    if (key_len == (size_t)-1 || val_len == (size_t)-1) {
        return -ENOMEM;
    }
    if (memchr(key, '\0', key_len) != NULL || memchr(key, '=', key_len) != NULL) {
        return -EINVAL;
    }
    if (val != NULL && val_len > 0 && memchr(val, '\0', val_len) != NULL) {
        return -EINVAL;
    }
    char *k = (char *)malloc(key_len + 1);
    char *v = (char *)malloc(val_len + 1);
    if (k == NULL || v == NULL) {
        free(k);
        free(v);
        return -ENOMEM;
    }
    memcpy(k, key, key_len);
    k[key_len] = '\0';
    if (val != NULL && val_len > 0) {
        memcpy(v, val, val_len);
    }
    v[val_len] = '\0';
    int rc = setenv(k, v, 1);
    int err = (rc == 0) ? 0 : -errno;
    free(k);
    free(v);
    return err;
}

int32_t gwn_chmod_path(const char *path, size_t path_len, uint32_t mode) {
    if (path == NULL || path_len == 0) {
        return -EINVAL;
    }
    char *p = (char *)malloc(path_len + 1);
    if (p == NULL) {
        return -ENOMEM;
    }
    memcpy(p, path, path_len);
    p[path_len] = '\0';
    int rc = chmod(p, (mode_t)mode);
    int err = (rc == 0) ? 0 : -errno;
    free(p);
    return err;
}

int32_t gwn_execvp_nul(const char *argv_nul, size_t argv_len) {
    if (argv_nul == NULL || argv_len == 0 || argv_nul[argv_len - 1] != '\0') {
        return -EINVAL;
    }
    size_t argc = 0;
    for (size_t i = 0; i < argv_len; i++) {
        if (argv_nul[i] == '\0') {
            argc++;
        }
    }
    if (argc == 0) {
        return -EINVAL;
    }
    char *buf = (char *)malloc(argv_len);
    if (buf == NULL) {
        return -ENOMEM;
    }
    memcpy(buf, argv_nul, argv_len);

    char **argv = (char **)calloc(argc + 1, sizeof(char *));
    if (argv == NULL) {
        free(buf);
        return -ENOMEM;
    }

    size_t idx = 0;
    char *start = buf;
    for (size_t i = 0; i < argv_len && idx < argc; i++) {
        if (buf[i] == '\0') {
            argv[idx++] = start;
            start = (i + 1 < argv_len) ? &buf[i + 1] : NULL;
        }
    }
    argv[argc] = NULL;

    execvp(argv[0], argv);
    int err = -errno;
    free(argv);
    free(buf);
    return err;
}
