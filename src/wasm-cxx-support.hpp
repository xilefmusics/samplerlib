#include <random>
#define random_device default_random_engine
#include <new>
#include <cstddef>

extern "C" void* samplerlib_wasm_alloc(std::size_t);
extern "C" void samplerlib_wasm_free(void*);

void* operator new(std::size_t size) {
    void* pointer = samplerlib_wasm_alloc(size);
    if (pointer == nullptr) {
        __builtin_trap();
    }
    return pointer;
}

void operator delete(void* pointer) noexcept {
    samplerlib_wasm_free(pointer);
}

void operator delete(void* pointer, std::size_t) noexcept {
    samplerlib_wasm_free(pointer);
}

void* operator new[](std::size_t size) {
    return operator new(size);
}

void operator delete[](void* pointer) noexcept {
    samplerlib_wasm_free(pointer);
}

void operator delete[](void* pointer, std::size_t) noexcept {
    samplerlib_wasm_free(pointer);
}

extern "C" [[noreturn]] void _ZNSt3__222__libcpp_verbose_abortEPKcz(const char*, ...) {
    __builtin_trap();
}
