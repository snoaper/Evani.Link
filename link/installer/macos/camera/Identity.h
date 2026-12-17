// The writer must be the signed Evani.Link agent from this developer team.
// A display name, path or PID alone is never permission to submit images.
#pragma once
#import "Frames.h"

static inline NSString *ELTeam(SecCodeRef code, NSString *identifier) {
    SecStaticCodeRef disk = NULL;
    if (!code || SecCodeCopyStaticCode(code, kSecCSDefaultFlags, &disk)) return nil;
    CFDictionaryRef raw = NULL;
    OSStatus result = SecCodeCopySigningInformation(disk, kSecCSSigningInformation, &raw);
    CFRelease(disk);
    if (result || !raw) return nil;
    NSDictionary *info = CFBridgingRelease(raw);
    NSString *team = info[(__bridge id)kSecCodeInfoTeamIdentifier];
    if (![info[(__bridge id)kSecCodeInfoIdentifier] isEqual:identifier] ||
        ![team isKindOfClass:NSString.class] || team.length != 10 ||
        [team rangeOfCharacterFromSet:[[NSCharacterSet characterSetWithCharactersInString:@"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"] invertedSet]].location != NSNotFound)
        return nil;
    return team;
}
static inline NSString *ELOwnTeam(NSString *identifier) {
    SecCodeRef selfCode = NULL;
    if (SecCodeCopySelf(kSecCSDefaultFlags, &selfCode)) return nil;
    NSString *team = ELTeam(selfCode, identifier);
    CFRelease(selfCode);
    return team;
}
static inline BOOL ELValidSignature(SecCodeRef code, NSString *identifier, NSString *team) {
    if (!team || ![ELTeam(code, identifier) isEqual:team]) return NO;
    NSString *expr = [NSString stringWithFormat:
        @"anchor apple generic and identifier \"%@\" and certificate leaf[subject.OU] = \"%@\"",
        identifier, team];
    SecRequirementRef req = NULL;
    if (SecRequirementCreateWithString((__bridge CFStringRef)expr, kSecCSDefaultFlags, &req)) return NO;
    OSStatus check = SecCodeCheckValidity(code, kSecCSDefaultFlags, req);
    CFRelease(req);
    return check == errSecSuccess;
}
static inline BOOL ELSourceAgent(CMIOExtensionClient *client) {
    if (!client || ![client.signingID isEqual:EL_AGENT] || client.pid <= 0) return NO;
    NSString *team = ELOwnTeam(EL_BUNDLE);
    if (!team) return NO;
    NSDictionary *attributes = @{(__bridge id)kSecGuestAttributePid:@(client.pid)};
    SecCodeRef code = NULL;
    if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attributes, kSecCSDefaultFlags, &code)) return NO;
    BOOL ok = ELValidSignature(code, EL_AGENT, team);
    CFRelease(code);
    return ok;
}
