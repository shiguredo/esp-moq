idf_component_register(
    SRCS "esp_usb_cam.c"
    INCLUDE_DIRS "include"
    REQUIRES
        espressif__usb_host_uvc
        espressif__usb
        esp_driver_jpeg
        esp_hw_support
        esp_timer
)
