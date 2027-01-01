idf_component_register(
    SRCS "esp_lcd_touch_cst3xx.c"
    INCLUDE_DIRS "include"
    REQUIRES
        esp_lcd
        esp_driver_i2c
        espressif__esp_lcd_touch
)
