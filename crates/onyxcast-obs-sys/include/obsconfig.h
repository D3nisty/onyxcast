/*
 * Stand-in for the obsconfig.h that CMake generates when libobs is built.
 * Used only to generate the Rust bindings; none of these values change the
 * libobs API on Windows.
 */
#pragma once

#define OBS_RELEASE_CANDIDATE 0
#define OBS_BETA 0
