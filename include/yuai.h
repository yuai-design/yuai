#ifndef YUAI_H
#define YUAI_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct YuaiVmHandle YuaiVmHandle;

uint8_t *yuai_compile(const uint8_t *src_ptr, size_t src_len, size_t *out_len);

YuaiVmHandle *yuai_vm_init(
    const uint8_t *bundle_ptr,
    size_t bundle_len,
    const char *route_json,
    char **out_batch_json
);

YuaiVmHandle *yuai_vm_init_with_target(
    const uint8_t *bundle_ptr,
    size_t bundle_len,
    const char *route_json,
    const char *target_json,
    char **out_batch_json
);

char *yuai_vm_set_target(YuaiVmHandle *vm, const char *target_json);
char *yuai_vm_stats_json(const YuaiVmHandle *vm);

YuaiVmHandle *yuai_vm_restore(
    const uint8_t *bundle_ptr,
    size_t bundle_len,
    const uint8_t *snap_ptr,
    size_t snap_len
);

char *yuai_vm_dispatch(YuaiVmHandle *vm, const char *input_json);
char *yuai_vm_tree_json(const YuaiVmHandle *vm);
uint8_t *yuai_vm_snapshot(const YuaiVmHandle *vm, size_t *out_len);
uint8_t *yuai_snapshot_sign(
    const uint8_t *snap_ptr,
    size_t snap_len,
    const uint8_t *secret_ptr,
    size_t secret_len,
    size_t *out_len
);
uint8_t *yuai_snapshot_verify(
    const uint8_t *signed_ptr,
    size_t signed_len,
    const uint8_t *secret_ptr,
    size_t secret_len,
    size_t *out_len
);

void yuai_vm_free(YuaiVmHandle *vm);
void yuai_string_free(char *ptr);
void yuai_bytes_free(uint8_t *ptr, size_t len);

#ifdef __cplusplus
}
#endif

#endif /* YUAI_H */
