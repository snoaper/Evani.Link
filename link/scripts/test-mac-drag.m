// Real AppKit types, private pasteboard, generated promises. No cursor
// movements, global clipboard access or permission prompts.
#import "../crates/link-input/native/drag.m"
#include <assert.h>

bool el_cancelled(void *ctx) { return false; }
void el_pressed(void *ctx) { abort(); }
void el_released(void *ctx, bool accepted) { abort(); }
bool el_write(void *ctx, size_t index, const char *path) { abort(); }
void el_finish(void *ctx, int32_t result) { abort(); }

int main(int argc, char **argv) {
    @autoreleasepool {
        assert(argc == 2);
        prepare();
        NSPasteboard *board = [NSPasteboard pasteboardWithUniqueName];
        NSURL *sample = [NSURL fileURLWithPath:[NSString stringWithUTF8String:argv[1]]];
        assert([board writeObjects:@[sample]]);
        NSArray *paths = el_read_drag(board);
        assert(paths.count == 1 && [paths.firstObject isEqual:sample.path]);
        [board clearContents];
        NSURL *site = [NSURL URLWithString:@"https://example.org/a?b=1#test"];
        assert([board writeObjects:@[site]]);
        assert([el_read_drag(board) isEqual:site.absoluteString]);
        [board clearContents];
        assert([board writeObjects:@[@"text selection"]]);
        assert(!el_read_drag(board));
        [board releaseGlobally];

        ELSource *source = [ELSource new];
        NSFilePromiseProvider *item = [[NSFilePromiseProvider alloc]
            initWithFileType:UTTypePNG.identifier delegate:source];
        item.userInfo = @{@"name":@"Sun.png",@"index":@0};
        assert([[source filePromiseProvider:item fileNameForType:UTTypePNG.identifier] isEqual:@"Sun.png"]);
        __block NSData *data = nil;
        dispatch_semaphore_t ready = dispatch_semaphore_create(0);
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
            uint8_t bytes[262144];
            size_t n = el_icon(sample.fileSystemRepresentation,bytes,sizeof(bytes));
            data = [NSData dataWithBytes:bytes length:n];
            dispatch_semaphore_signal(ready);
        });
        double deadline=NSProcessInfo.processInfo.systemUptime+10;
        while (dispatch_semaphore_wait(ready,DISPATCH_TIME_NOW)) {
            assert(NSProcessInfo.processInfo.systemUptime < deadline);
            el_pump();
        }
        NSImage *image = [[NSImage alloc] initWithData:data];
        assert(image && image.size.width == 96 && image.size.height == 96);
        NSDraggingItem *drag = [[NSDraggingItem alloc] initWithPasteboardWriter:item];
        [drag setDraggingFrame:NSMakeRect(0,0,64,64) contents:image];
        assert(drag.draggingFrame.size.width == 64);
        puts("AppKit URLs, Finder promise and 96px preview passed.");
    }
    return 0;
}
