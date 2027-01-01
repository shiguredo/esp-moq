idf_component_register(
    SRCS "corep4x_bsp.cpp"
    INCLUDE_DIRS "include"
    REQUIRES
        esp_lcd
        esp_driver_i2c
        esp_hw_support
        espressif__esp_lvgl_port
        lvgl__lvgl
        m5stack__m5ioe1
        m5stack__m5pm1
        kevincoooool__esp_lcd_st7102
        esp_lcd_touch_cst3xx
        espressif__esp_lcd_touch
)
