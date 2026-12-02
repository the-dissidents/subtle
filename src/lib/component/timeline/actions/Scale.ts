import { TimelineInput } from "../Input.svelte";
import type { TimelineLayout } from "../Layout";
import { TimelineAction } from "./TimelineAction";

export class Scale extends TimelineAction {
    private origScale: number;
    private deregister: () => void;

    constructor(self: TimelineInput, layout: TimelineLayout, e0: MouseEvent) {
        super(self, layout, e0);
        this.origScale = this.layout.scale;
        this.deregister = self.registerInterruptKey();
    }

    override async onDrag(_offsetX: number, _offsetY: number, ev: MouseEvent) {
        const nextScale = Math.min(500, Math.max(
            this.origScale / Math.pow(1.03, (this.e0.clientX - ev.clientX)),
            this.layout.width / this.layout.positionSpan,
            0.15
        ));
        const nextOffset = this.origPos - this.e0.offsetX / nextScale;
        await this.layout.setScaleAndOffset(nextScale, nextOffset);
    }

    override onDragEnd(): Promise<void> | void {
        this.deregister();
    }
}
