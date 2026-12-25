if(NOT CMAKE_SCRIPT_MODE_FILE)
    file(GLOB NOVA_SOURCES CONFIGURE_DEPENDS "${CMAKE_CURRENT_LIST_DIR}/*.c")
endif()
idf_component_register(SRCS ${NOVA_SOURCES} INCLUDE_DIRS "include"
    REQUIRES wolfssl json)
target_compile_options(${COMPONENT_LIB} PRIVATE -Werror)
