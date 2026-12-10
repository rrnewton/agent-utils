// gpuhold: allocate N GiB of GPU memory via the CUDA driver API and hold it.
// Needs only libcuda (on WSL2: /usr/lib/wsl/lib). Acceptance-test GPU load.
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
typedef int (*f_init)(unsigned); typedef int (*f_dev)(int*, int);
typedef int (*f_ctx)(void**, unsigned, int); typedef int (*f_alloc)(unsigned long long*, size_t);
typedef int (*f_set)(unsigned long long, unsigned char, size_t);
int main(int argc, char** argv) {
  int gib = argc > 1 ? atoi(argv[1]) : 4;
  void* h = dlopen("libcuda.so.1", RTLD_NOW);
  if (!h) { fprintf(stderr, "dlopen: %s\n", dlerror()); return 1; }
  f_init cuInit = (f_init)dlsym(h, "cuInit"); f_dev cuDeviceGet = (f_dev)dlsym(h, "cuDeviceGet");
  f_ctx cuCtxCreate = (f_ctx)dlsym(h, "cuCtxCreate_v2"); f_alloc cuMemAlloc = (f_alloc)dlsym(h, "cuMemAlloc_v2");
  f_set cuMemsetD8 = (f_set)dlsym(h, "cuMemsetD8_v2");
  int dev, r; void* ctx;
  if ((r = cuInit(0)) || (r = cuDeviceGet(&dev, 0)) || (r = cuCtxCreate(&ctx, 0, dev))) { fprintf(stderr, "cuda init %d\n", r); return 1; }
  for (int i = 0; i < gib; i++) {
    unsigned long long p;
    if ((r = cuMemAlloc(&p, 1ull << 30))) { fprintf(stderr, "alloc %d failed %d\n", i, r); return 1; }
    cuMemsetD8(p, 1, 1ull << 30);
  }
  printf("holding %d GiB on GPU\n", gib); fflush(stdout);
  for (;;) pause();
}
