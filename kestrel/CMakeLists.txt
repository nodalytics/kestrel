cmake_minimum_required(VERSION 3.24)
project(kestrel LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

set(KESTREL_DATA "${CMAKE_CURRENT_SOURCE_DIR}/../research" CACHE PATH "directory holding models/ and blueprint/pack/")
option(KESTREL_CORE_ONLY "the core and its checks only: no connectors, server or daemon (no OpenSSL needed)" OFF)
option(KESTREL_STATIC "link the C and C++ runtimes statically (portable release binaries)" OFF)
option(KESTREL_NATIVE "compile for this machine's CPU (faster re-solves; the binary may not run elsewhere)" OFF)

include(FetchContent)
FetchContent_Declare(json URL https://github.com/nlohmann/json/releases/download/v3.11.3/json.tar.xz
                     URL_HASH SHA256=d6c65aca6b1ed68e7a182f4757257b107ae403032760ed6ef121c9d55e81757d)
FetchContent_Declare(phe GIT_REPOSITORY https://github.com/HenryRLee/PokerHandEvaluator.git
                     GIT_TAG 10be452e4c1ee40a6a56f06457f46bff27ca495a SOURCE_SUBDIR no-cmake)
FetchContent_Declare(iso GIT_REPOSITORY https://github.com/kdub0/hand-isomorphism.git
                     GIT_TAG dabcee4a84c1d62ee6ded9b6ff02ece6823fcc0f SOURCE_SUBDIR no-cmake)
FetchContent_MakeAvailable(json phe iso)

add_library(kestrel_cards STATIC
  ${phe_SOURCE_DIR}/cpp/src/evaluator5.c ${phe_SOURCE_DIR}/cpp/src/evaluator6.c ${phe_SOURCE_DIR}/cpp/src/evaluator7.c
  ${phe_SOURCE_DIR}/cpp/src/hash.c ${phe_SOURCE_DIR}/cpp/src/hashtable.c ${phe_SOURCE_DIR}/cpp/src/hashtable5.c
  ${phe_SOURCE_DIR}/cpp/src/hashtable6.c ${phe_SOURCE_DIR}/cpp/src/hashtable7.c ${phe_SOURCE_DIR}/cpp/src/dptables.c
  ${phe_SOURCE_DIR}/cpp/src/tables_bitwise.c
  ${iso_SOURCE_DIR}/src/hand_index.c ${iso_SOURCE_DIR}/src/deck.c)
set_target_properties(kestrel_cards PROPERTIES C_STANDARD 99 POSITION_INDEPENDENT_CODE ON)
target_include_directories(kestrel_cards PUBLIC ${phe_SOURCE_DIR}/cpp/include ${iso_SOURCE_DIR}/src)

add_library(kestrel_core
  core/src/table.cpp core/src/icm.cpp core/src/net.cpp core/src/buckets.cpp core/src/headsup.cpp core/src/resolve.cpp
  core/src/texassolver.cpp core/src/luck.cpp core/src/models.cpp core/src/practice.cpp core/src/ninemax_spot.cpp core/src/ninemax_search.cpp core/src/play_rules.cpp
  connectors/src/codec_acpc.cpp)
target_include_directories(kestrel_core PUBLIC core/include connectors/include)
target_link_libraries(kestrel_core PUBLIC nlohmann_json::nlohmann_json PRIVATE kestrel_cards)
find_package(OpenMP)
if(OpenMP_CXX_FOUND)
  target_link_libraries(kestrel_core PRIVATE OpenMP::OpenMP_CXX)
endif()

add_executable(kestrel_selftest tools/selftest.cpp)
target_link_libraries(kestrel_selftest PRIVATE kestrel_core)
# the C++ side of the Rust port's comparison (rust/, tools/compare_core_dumps.py); not installed
add_executable(kestrel_core_dump tools/core_dump.cpp)
target_link_libraries(kestrel_core_dump PRIVATE kestrel_core)
add_executable(kestrel_cards_dump tools/cards_dump.cpp)
target_link_libraries(kestrel_cards_dump PRIVATE kestrel_core kestrel_cards)
add_executable(kestrel_spot_dump tools/spot_dump.cpp)
target_link_libraries(kestrel_spot_dump PRIVATE kestrel_core)
add_executable(kestrel_hu_dump tools/hu_dump.cpp)
target_link_libraries(kestrel_hu_dump PRIVATE kestrel_core)
add_executable(kestrel_luck_dump tools/luck_dump.cpp)
target_link_libraries(kestrel_luck_dump PRIVATE kestrel_core)
add_executable(kestrel_models_dump tools/models_dump.cpp)
target_link_libraries(kestrel_models_dump PRIVATE kestrel_core)
add_executable(kestrel_practice_dump tools/practice_dump.cpp)
target_link_libraries(kestrel_practice_dump PRIVATE kestrel_core)
add_executable(kestrel_resolve_check tools/resolve_check.cpp)
target_link_libraries(kestrel_resolve_check PRIVATE kestrel_core)
add_executable(kestrel_hu_check tools/hu_check.cpp)  # heads-up engine checks the parity vectors cannot see
target_link_libraries(kestrel_hu_check PRIVATE kestrel_core)
add_executable(kestrel_play_rules_check tools/play_rules_check.cpp)  # purify, the three-way fold, the shove read
target_link_libraries(kestrel_play_rules_check PRIVATE kestrel_core)
add_test(NAME play_rules_check COMMAND kestrel_play_rules_check)
add_executable(kestrel_field_icm_check tools/field_icm_check.cpp)  # ICM over a multi-table tournament's field
target_link_libraries(kestrel_field_icm_check PRIVATE kestrel_core)
add_test(NAME field_icm_check COMMAND kestrel_field_icm_check)
target_compile_definitions(kestrel_hu_check PRIVATE KESTREL_TESTDATA="${CMAKE_CURRENT_SOURCE_DIR}/testdata")
if(OpenMP_CXX_FOUND)  # search against the network alone, paired (a research check, not shipped)
  add_executable(kestrel_search_match tools/search_match.cpp)
  target_link_libraries(kestrel_search_match PRIVATE kestrel_core OpenMP::OpenMP_CXX)
endif()
add_executable(kestrel_search_check tools/search_check.cpp)  # search's bounty scoring, ESS floor and CRN (B3)
target_link_libraries(kestrel_search_check PRIVATE kestrel_core)
set(KESTREL_BINARIES kestrel_selftest)
# SQLite, built in (the amalgamation, 3.54.1: SHA3-256 checked against sqlite.org's download page), for kestrel.db
FetchContent_Declare(sqlite URL https://www.sqlite.org/2026/sqlite-amalgamation-3540100.zip
                     URL_HASH SHA256=0a9c8e34352dad46006aa82836d5383bff9dc6bc9ce5a60553c05aa30e6ad1f9)
FetchContent_MakeAvailable(sqlite)
add_library(kestrel_sqlite STATIC ${sqlite_SOURCE_DIR}/sqlite3.c)
target_include_directories(kestrel_sqlite PUBLIC ${sqlite_SOURCE_DIR})
target_compile_definitions(kestrel_sqlite PRIVATE SQLITE_THREADSAFE=1 SQLITE_OMIT_LOAD_EXTENSION SQLITE_DQS=0
                           SQLITE_DEFAULT_WAL_SYNCHRONOUS=1)
find_package(Threads REQUIRED)
target_link_libraries(kestrel_sqlite PRIVATE Threads::Threads)
# what Kestrel keeps of the tables it plays (the database, the opponent book and profiles, the collusion read): no
# network, so it builds in the core-only configuration too
add_library(kestrel_records connectors/src/store.cpp connectors/src/profile.cpp connectors/src/opponents.cpp
  connectors/src/behaviour.cpp)
target_link_libraries(kestrel_records PUBLIC kestrel_core PRIVATE kestrel_sqlite kestrel_cards)
# the C++ side of the Rust port's connector checks (rust/src/bin/connectors_check.rs); not installed
add_executable(kestrel_connectors_dump tools/connectors_dump.cpp)
target_link_libraries(kestrel_connectors_dump PRIVATE kestrel_records)

if(NOT KESTREL_CORE_ONLY)
  find_package(OpenSSL REQUIRED)
  set(HTTPLIB_REQUIRE_OPENSSL ON CACHE BOOL "" FORCE)
  set(HTTPLIB_USE_ZLIB_IF_AVAILABLE OFF CACHE BOOL "" FORCE)
  set(HTTPLIB_USE_BROTLI_IF_AVAILABLE OFF CACHE BOOL "" FORCE)
  set(HTTPLIB_USE_ZSTD_IF_AVAILABLE OFF CACHE BOOL "" FORCE)
  FetchContent_Declare(httplib GIT_REPOSITORY https://github.com/yhirose/cpp-httplib.git GIT_TAG v0.18.3)
  set(YAML_CPP_BUILD_TESTS OFF CACHE BOOL "" FORCE)
  set(YAML_CPP_BUILD_TOOLS OFF CACHE BOOL "" FORCE)
  set(YAML_CPP_BUILD_CONTRIB OFF CACHE BOOL "" FORCE)
  set(YAML_BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
  set(CMAKE_POLICY_VERSION_MINIMUM 3.5)
  FetchContent_Declare(yaml-cpp GIT_REPOSITORY https://github.com/jbeder/yaml-cpp.git GIT_TAG 0.8.0)
  set(USE_TLS ON CACHE BOOL "" FORCE)        # wss:// connectors (Open Poker), through the same OpenSSL as https
  set(USE_OPEN_SSL ON CACHE BOOL "" FORCE)
  set(USE_ZLIB OFF CACHE BOOL "" FORCE)
  set(IXWEBSOCKET_INSTALL OFF CACHE BOOL "" FORCE)
  FetchContent_Declare(ixwebsocket GIT_REPOSITORY https://github.com/machinezone/IXWebSocket.git
                       GIT_TAG 2efe037c9cc96fd536774f17bdb5215161ee5087)
  FetchContent_MakeAvailable(httplib yaml-cpp ixwebsocket)
  if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
    target_compile_options(yaml-cpp PRIVATE -include cstdint)
  endif()

  add_library(kestrel_connectors connectors/src/connector.cpp connectors/src/session.cpp connectors/src/server.cpp
    connectors/src/gateway.cpp)
  target_link_libraries(kestrel_connectors PUBLIC kestrel_core kestrel_records PRIVATE httplib::httplib yaml-cpp::yaml-cpp ixwebsocket kestrel_sqlite)
  add_executable(kestreld tools/kestreld.cpp)
  target_link_libraries(kestreld PRIVATE kestrel_core kestrel_connectors httplib::httplib)
  if(OpenMP_CXX_FOUND)
    target_link_libraries(kestreld PRIVATE OpenMP::OpenMP_CXX)
  endif()
  list(APPEND KESTREL_BINARIES kestreld)
  add_executable(kestrel_connector_dump tools/connector_dump.cpp)  # the Rust port's connector-file checks
  target_link_libraries(kestrel_connector_dump PRIVATE kestrel_connectors)
  add_executable(kestrel_behaviour_check tools/behaviour_check.cpp)  # the collusion detector on synthetic tables
  target_link_libraries(kestrel_behaviour_check PRIVATE kestrel_connectors)
  add_test(NAME behaviour_check COMMAND kestrel_behaviour_check --hands 4000)
  if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
    target_compile_options(kestrel_connectors PRIVATE -Wall -Wextra)
  endif()
  # the desktop app (Qt 6 Widgets): a client of kestreld's local API, built when Qt is found
  option(KESTREL_QT "build the desktop app when Qt 6 is found" ON)
  if(KESTREL_QT)
    find_package(Qt6 6.5 QUIET COMPONENTS Widgets Network)
    if(Qt6_FOUND)
      qt_add_executable(kestrel-app WIN32 MACOSX_BUNDLE app/main.cpp app/client.cpp app/window.cpp app/tableview.cpp app/study.cpp app/app.qrc)
      set_target_properties(kestrel-app PROPERTIES AUTOMOC ON AUTORCC ON OUTPUT_NAME Kestrel)
      if(UNIX AND NOT APPLE)  # the installed app loads the Qt bundled beside it (lib/), never the system's
        set_target_properties(kestrel-app PROPERTIES INSTALL_RPATH "$ORIGIN/../lib")
      endif()
      target_link_libraries(kestrel-app PRIVATE Qt6::Widgets Qt6::Network)
      message(STATUS "Kestrel desktop app: Qt ${Qt6_VERSION}")
    else()
      message(STATUS "Kestrel desktop app: skipped (no Qt 6 Widgets and Network)")
    endif()
  endif()
endif()

if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
  target_compile_options(kestrel_core PRIVATE -Wall -Wextra)
endif()
if(KESTREL_NATIVE AND CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
  target_compile_options(kestrel_core PRIVATE -march=native)
endif()
if(KESTREL_STATIC AND (MINGW OR CMAKE_SYSTEM_NAME STREQUAL "Linux"))
  foreach(t ${KESTREL_BINARIES})
    target_link_options(${t} PRIVATE -static-libgcc -static-libstdc++ $<$<BOOL:${MINGW}>:-static>)
  endforeach()
endif()

enable_testing()
add_test(NAME selftest
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --model ${KESTREL_DATA}/models/ninemax/nm17 --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME hu_check  # off-tree mappings stable within a hand, TexasSolver's effective stack, the re-solve floor switch
         COMMAND kestrel_hu_check --pack ${KESTREL_DATA}/blueprint/pack --resolve-iters 30)  # 30: 17 s, not 100 s
if(TARGET kestreld AND UNIX)  # a local kestreld probed with curl: malformed input is a 400, shutdown refuses a public Host
  add_test(NAME server_check COMMAND ${CMAKE_CURRENT_SOURCE_DIR}/tools/server_check.sh $<TARGET_FILE:kestreld>)
endif()
add_test(NAME selftest_pko  # progressive knockouts: bounty features and equity, against nm30 (the PKO model) and its vectors
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm30.json
                 --model ${KESTREL_DATA}/models/ninemax/nm30 --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_default  # the default 9-max model, nm51, against its vectors
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm51.json
                 --model ${KESTREL_DATA}/models/ninemax/nm51 --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_pro  # nm51-pro, the pro's way of playing: its network and the pro's rule set (play_rules.hpp)
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm51-pro.json
                 --model ${KESTREL_DATA}/models/ninemax/nm51-pro --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_mined  # mined rules (play_rules.hpp) against research's mined_rules.py, on nm51-pro with test rules
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm51-pro-mined.json
                 --model ${KESTREL_DATA}/models/ninemax/nm51-pro --pack ${KESTREL_DATA}/blueprint/pack
                 --mined ${CMAKE_CURRENT_SOURCE_DIR}/testdata/mined_rules_test.json)
add_test(NAME selftest_nm25_pro  # nm25-pro, a pro model: its network and the pro's rule set
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm25-pro.json
                 --model ${KESTREL_DATA}/models/ninemax/nm25-pro --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_nm46_pro  # nm46-pro, a pro model: its network and the pro's rule set
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm46-pro.json
                 --model ${KESTREL_DATA}/models/ninemax/nm46-pro --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_nm51_pro2  # nm51-pro2, a pro model: its network and the pro's rule set
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm51-pro2.json
                 --model ${KESTREL_DATA}/models/ninemax/nm51-pro2 --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_nm46  # nm46, shipped beside the default, against its vectors
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm46.json
                 --model ${KESTREL_DATA}/models/ninemax/nm46 --pack ${KESTREL_DATA}/blueprint/pack)
add_test(NAME selftest_cash6  # 6-max cash (no ICM, deep stacks, three empty seats), against nm37 and its vectors
         COMMAND kestrel_selftest --vectors ${CMAKE_CURRENT_SOURCE_DIR}/testdata
                 --nine-max ${CMAKE_CURRENT_SOURCE_DIR}/testdata/vectors_nm37.json
                 --model ${KESTREL_DATA}/models/ninemax/nm37 --pack ${KESTREL_DATA}/blueprint/pack)

add_test(NAME search_check  # search: the trainer's reward with bounties (nm30), the ESS floor, CRN (nm25)
         COMMAND kestrel_search_check --data ${KESTREL_DATA} --spots 2 --repeats 4)

include(GNUInstallDirs)
install(TARGETS ${KESTREL_BINARIES} RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR})
if(TARGET kestrel-app)  # Qt's shared libraries: not linked statically; the release bundles them beside the app
  install(TARGETS kestrel-app RUNTIME DESTINATION ${CMAKE_INSTALL_BINDIR} BUNDLE DESTINATION .)
  option(KESTREL_DEPLOY_QT "copy Qt's libraries and plugins into the install (release packages)" OFF)
  if(KESTREL_DEPLOY_QT)
    qt_generate_deploy_app_script(TARGET kestrel-app OUTPUT_SCRIPT kestrel_deploy NO_UNSUPPORTED_PLATFORM_ERROR)
    install(SCRIPT ${kestrel_deploy})
  endif()
endif()
install(FILES README.md docs/design.md DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel)
install(PROGRAMS packaging/install-desktop.sh DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel)
install(FILES connectors/slumbot.yaml DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/connectors)
install(DIRECTORY web/ DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/web)
install(DIRECTORY assets/ DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/assets)
install(DIRECTORY testdata DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel)
# nm51 is the default (ServeOptions::nine_max_default); nm51-pro an option that plays the pro's way (his rule set); nm46 an option against aggressive tables; nm25 the previous champion, nm17 the one before; nm30 bounty (PKO) tournaments; nm37
# 6-max cash (experimental: its exploiter still finds +5.6 bb/100)
foreach(m nm51 nm51-pro nm51-pro2 nm46-pro nm25-pro nm46 nm25 nm17 nm30 nm37)
  install(FILES ${KESTREL_DATA}/models/ninemax/${m}/net.bin ${KESTREL_DATA}/models/ninemax/${m}/net.json
          DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/models/ninemax/${m} OPTIONAL)
endforeach()
option(KESTREL_SHIP_PACK "include the heads-up data pack (about 80 MB) in the install, so heads-up tables work out of the box" OFF)
# The pack carries the 8-bit strategy (avg.u8, 55 MB), not training's avg.f32 (222 MB), on purpose. Measured on run2
# (2026-11-24, all 20.3 M node-bucket rows): the 8-bit policy moves a row by 0.066% total variation on average (99th
# percentile 0.32%, worst 0.94%), and the actions it rounds to zero carry 0.014% of the probability; Kestrel purifies
# every action under 5% (HUBlueprint purify 0.05) before it plays, so those are dropped either way. Four times the
# download for no measurable change. A local build reads avg.f32 when the pack folder has it (HUBlueprint prefers it).
if(KESTREL_SHIP_PACK)
  foreach(f tree.tsv avg.u8 flop_buckets.u8 turn_buckets.u8 river_cuts.f32 meta.txt)
    install(FILES ${KESTREL_DATA}/blueprint/pack/${f} DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/pack)
  endforeach()
endif()
install(FILES ${phe_SOURCE_DIR}/LICENSE DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/licenses
        RENAME PokerHandEvaluator.txt OPTIONAL)
install(FILES ${iso_SOURCE_DIR}/LICENSE.txt DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/licenses
        RENAME hand-isomorphism.txt OPTIONAL)
install(FILES ${json_SOURCE_DIR}/LICENSE.MIT DESTINATION ${CMAKE_INSTALL_DATADIR}/kestrel/licenses
        RENAME nlohmann-json.txt OPTIONAL)
