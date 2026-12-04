#import "CPrivate.h"
#import <dlfcn.h>
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
int vsc_psn_for_pid(pid_t pid, ProcessSerialNumber *psn) { return (int)GetProcessForPID(pid, psn); }
pid_t vsc_front_pid(void) {
    static int (*get)(ProcessSerialNumber *) = NULL;
    if (!get) get = dlsym(RTLD_DEFAULT, "_SLPSGetFrontProcess");
    if (!get) return 0;
    ProcessSerialNumber psn = {0, 0};
    if (get(&psn) != 0) return 0;
    pid_t pid = 0;
    if (GetProcessPID(&psn, &pid) != noErr) return 0;
    return pid;
}
