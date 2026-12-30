cmake_minimum_required(VERSION 3.13)

# Needs the Pico SDK (PICO_SDK_PATH) and Pico-PIO-USB (PICO_PIO_USB_PATH).
# The same build runs on a Pico and a Pico W: it finds out which one it is on.
set(PICO_BOARD pico_w CACHE STRING "")
if(NOT DEFINED PICO_PIO_USB_PATH)
    set(PICO_PIO_USB_PATH $ENV{PICO_PIO_USB_PATH})
endif()

include($ENV{PICO_SDK_PATH}/external/pico_sdk_import.cmake)
project(jl_tweaker_firmware C CXX ASM)
set(CMAKE_C_STANDARD 11)
pico_sdk_init()

add_executable(jl_tweaker_firmware src/main.c src/bridge.c src/usb_descriptors.c)
target_include_directories(jl_tweaker_firmware PRIVATE src)
target_compile_definitions(jl_tweaker_firmware PRIVATE PICO_STACK_SIZE=0x1000 PICO_CORE1_STACK_SIZE=0x1000)
target_compile_options(jl_tweaker_firmware PRIVATE -Wall -Wextra)
target_link_libraries(jl_tweaker_firmware
    pico_stdlib pico_multicore pico_unique_id hardware_pio hardware_dma
    hardware_adc pico_cyw43_arch_none
    tinyusb_device tinyusb_host tinyusb_pico_pio_usb)
set_target_properties(jl_tweaker_firmware PROPERTIES OUTPUT_NAME jl-tweaker-firmware)
pico_add_extra_outputs(jl_tweaker_firmware)
