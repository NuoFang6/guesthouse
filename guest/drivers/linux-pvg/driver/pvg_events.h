/* SPDX-License-Identifier: GPL-2.0 */
/*
 * The driver's codes for what it notes: every refusal and fault it has a
 * reason for, and a few things that are no fault but tell what happened
 * around one. Each goes into the ring of events that debugfs' file `events`
 * shows, and those that are faults into the kernel's log too, with the same
 * code at the start of the line ("E60 mode-not-set: ..."), both written by
 * pvg_report(), so that the two cannot drift apart. See the README.
 *
 * The numbers and names are stable: a script reads them. A new code gets a
 * new number; one that is no longer written keeps its number unused.
 *
 * Each line: the number, the name in C, the name in events and the log, how
 * the log gets it, and in the comment what the event's numbers a, b and c
 * are. The log: NONE only in events, ERR and WARN a line each time, ERR_RL
 * and WARN_RL as the kernel's ratelimit lets them, for a code that can come
 * in a storm; then the event is let through or held back with the line.
 */
#ifndef PVG_EVENTS_H
#define PVG_EVENTS_H

#define PVG_EVENT_LIST(X)							\
	/* The display shows a mode: a width, b height */			\
	X(3, MODE_SET, "mode-set", NONE)					\
	/* A mode was not set: a width, b height, c the error */		\
	X(60, MODE_NOT_SET, "mode-not-set", ERR)				\
	/* No memory for a picture: a 0 a frame's copy, 1 a black one */	\
	X(64, PICTURE_MEMORY, "picture-memory", ERR_RL)				\
	/* The probe failed: a 2 MSI, 5 display, 6 Kosmodrom, b the error */	\
	X(70, PROBE_FAILED, "probe-failed", ERR)				\
	/* The firmware's framebuffer stayed: a the error */			\
	X(71, FIRMWARE_STAYS, "firmware-stays", WARN)

#define PVG_LOG_NONE		0
#define PVG_LOG_ERR		1
#define PVG_LOG_WARN		2
#define PVG_LOG_RL		4
#define PVG_LOG_ERR_RL		(PVG_LOG_ERR | PVG_LOG_RL)
#define PVG_LOG_WARN_RL		(PVG_LOG_WARN | PVG_LOG_RL)

enum pvg_code {
#define PVG_CODE_ENUM(number, id, name, log) PVG_##id = number,
	PVG_EVENT_LIST(PVG_CODE_ENUM)
#undef PVG_CODE_ENUM
};

/* Inline, so that a call with a constant code folds to the string. */
static inline const char *pvg_code_name(enum pvg_code code)
{
	switch (code) {
#define PVG_CODE_NAME(number, id, name, log) case PVG_##id: return name;
	PVG_EVENT_LIST(PVG_CODE_NAME)
#undef PVG_CODE_NAME
	}
	return "unknown";
}

static inline int pvg_code_log(enum pvg_code code)
{
	switch (code) {
#define PVG_CODE_LOG(number, id, name, log) case PVG_##id: return PVG_LOG_##log;
	PVG_EVENT_LIST(PVG_CODE_LOG)
#undef PVG_CODE_LOG
	}
	return PVG_LOG_NONE;
}

#endif
