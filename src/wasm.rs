use serde::Serialize;

use crate::{
    execute_panel_program, find_program_start, memory_to_program, Imsai8080, PanelProgram,
    PanelSwitch,
};

pub struct WasmImsai {
    emu: Imsai8080,
    out_buf: Vec<u8>,
}

impl WasmImsai {
    fn new() -> Self {
        let mut emu = Imsai8080::new();
        emu.bus.serial().set_auto_render(false);
        Self {
            emu,
            out_buf: Vec::with_capacity(4096),
        }
    }

    fn set_buf(&mut self, bytes: &[u8]) -> *const u8 {
        self.out_buf.clear();
        self.out_buf.extend_from_slice(bytes);
        self.out_buf.as_ptr()
    }
}

#[derive(Serialize)]
struct LedsSnapshot {
    address: u16,
    data: u8,
    programmed_output: u8,
    run: bool,
    wait: bool,
    hlta: bool,
    m1: bool,
    memr: bool,
    mwrt: bool,
    ior: bool,
    iow: bool,
    int: bool,
    hlda: bool,
    power: bool,
}

#[derive(Serialize)]
struct CpuSnapshot {
    a: u8,
    b: u8,
    c: u8,
    d: u8,
    e: u8,
    h: u8,
    l: u8,
    sp: u16,
    pc: u16,
    s: bool,
    z: bool,
    ac: bool,
    p: bool,
    cy: bool,
    inte: bool,
    halted: bool,
    cycles: u64,
}

#[derive(Serialize)]
struct DiskSnapshot {
    drive_a: bool,
    drive_b: bool,
    track: u8,
    sector: u8,
}

#[derive(Serialize)]
struct IoLogEntry {
    cycle: u64,
    address: u16,
    data: u8,
    is_io: bool,
    is_write: bool,
    is_output: bool,
}

#[derive(Serialize)]
struct StateSnapshot {
    running: bool,
    address_switches: u16,
    data_switches: u8,
    leds: LedsSnapshot,
    cpu: CpuSnapshot,
    disk: DiskSnapshot,
    io_log: Vec<IoLogEntry>,
}

fn bits16_to_u16(bits: &[bool; 16]) -> u16 {
    let mut v = 0u16;
    for (i, &b) in bits.iter().enumerate() {
        if b {
            v |= 1 << (15 - i);
        }
    }
    v
}

fn bits8_to_u8(bits: &[bool; 8]) -> u8 {
    let mut v = 0u8;
    for (i, &b) in bits.iter().enumerate() {
        if b {
            v |= 1 << (7 - i);
        }
    }
    v
}

#[no_mangle]
pub extern "C" fn imsai_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

#[no_mangle]
pub unsafe extern "C" fn imsai_dealloc(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        let _ = Vec::from_raw_parts(ptr, 0, len);
    }
}

#[no_mangle]
pub extern "C" fn imsai_new() -> *mut WasmImsai {
    Box::into_raw(Box::new(WasmImsai::new()))
}

#[no_mangle]
pub unsafe extern "C" fn imsai_reset(ptr: *mut WasmImsai) {
    let inst = &mut *ptr;
    inst.emu = Imsai8080::new();
    inst.emu.bus.serial().set_auto_render(false);
}

#[no_mangle]
pub unsafe extern "C" fn imsai_last_len(ptr: *mut WasmImsai) -> usize {
    let inst = &*ptr;
    inst.out_buf.len()
}

#[no_mangle]
pub unsafe extern "C" fn imsai_set_address_switches(ptr: *mut WasmImsai, addr: u16) {
    let inst = &mut *ptr;
    inst.emu.panel.set_address_switches(addr);
}

#[no_mangle]
pub unsafe extern "C" fn imsai_set_data_switches(ptr: *mut WasmImsai, data: u8) {
    let inst = &mut *ptr;
    inst.emu.panel.set_data_switches(data);
}

#[no_mangle]
pub unsafe extern "C" fn imsai_press_switch(ptr: *mut WasmImsai, sw: u8) {
    let inst = &mut *ptr;
    let switch = match sw {
        0 => PanelSwitch::RunStop,
        1 => PanelSwitch::SingleStep,
        2 => PanelSwitch::Examine,
        3 => PanelSwitch::Deposit,
        4 => PanelSwitch::ExamineNext,
        5 => PanelSwitch::DepositNext,
        _ => return,
    };
    if matches!(switch, PanelSwitch::SingleStep) {
        inst.emu.single_step();
    } else {
        inst.emu.panel.press_switch(switch);
        inst.emu.process_panel();
    }
}

#[no_mangle]
pub unsafe extern "C" fn imsai_run_batch(ptr: *mut WasmImsai, max_instructions: u32) -> u32 {
    let inst = &mut *ptr;
    inst.emu.run_batch(max_instructions as u64) as u32
}

#[no_mangle]
pub unsafe extern "C" fn imsai_take_serial_out(ptr: *mut WasmImsai) -> *const u8 {
    let inst = &mut *ptr;
    let bytes = inst.emu.bus.serial().channel_a_mut().take_output();
    inst.set_buf(&bytes)
}

#[no_mangle]
pub unsafe extern "C" fn imsai_send_key(ptr: *mut WasmImsai, byte: u8) {
    let inst = &mut *ptr;
    let s = [byte];
    if let Ok(text) = std::str::from_utf8(&s) {
        inst.emu.bus.serial().type_text(text);
    } else {
        inst.emu.bus.serial().channel_a_mut().inject_rx_byte(byte);
    }
}

#[no_mangle]
pub unsafe extern "C" fn imsai_clear_io_log(ptr: *mut WasmImsai) {
    let inst = &mut *ptr;
    inst.emu.panel.clear_io_log();
}

#[no_mangle]
pub unsafe extern "C" fn imsai_get_state_json(ptr: *mut WasmImsai) -> *const u8 {
    let inst = &mut *ptr;
    let leds = inst.emu.panel.leds();
    let cpu = &inst.emu.cpu;
    let tarbell = inst.emu.bus.tarbell_ref();
    let log = inst.emu.panel.io_log();
    let tail_start = log.len().saturating_sub(24);
    let io_log = log[tail_start..]
        .iter()
        .map(|e| IoLogEntry {
            cycle: e.cycle,
            address: e.address,
            data: e.data,
            is_io: e.is_io,
            is_write: e.is_write,
            is_output: e.is_output,
        })
        .collect();

    let snap = StateSnapshot {
        running: inst.emu.panel.is_running(),
        address_switches: inst.emu.panel.address_switches(),
        data_switches: inst.emu.panel.data_switches(),
        leds: LedsSnapshot {
            address: bits16_to_u16(&leds.address),
            data: bits8_to_u8(&leds.data),
            programmed_output: bits8_to_u8(&leds.programmed_output),
            run: leds.run,
            wait: leds.wait,
            hlta: leds.hlta,
            m1: leds.m1,
            memr: leds.memr,
            mwrt: leds.mwrt,
            ior: leds.ior,
            iow: leds.iow,
            int: leds.int,
            hlda: leds.hlda,
            power: leds.power,
        },
        cpu: CpuSnapshot {
            a: cpu.a,
            b: cpu.b,
            c: cpu.c,
            d: cpu.d,
            e: cpu.e,
            h: cpu.h,
            l: cpu.l,
            sp: cpu.sp,
            pc: cpu.pc,
            s: cpu.flags.s,
            z: cpu.flags.z,
            ac: cpu.flags.ac,
            p: cpu.flags.p,
            cy: cpu.flags.cy,
            inte: cpu.inte,
            halted: cpu.halted,
            cycles: cpu.cycles,
        },
        disk: DiskSnapshot {
            drive_a: tarbell.has_disk(0),
            drive_b: tarbell.has_disk(1),
            track: tarbell.current_track(),
            sector: tarbell.current_sector(),
        },
        io_log,
    };

    let json = serde_json::to_vec(&snap).unwrap_or_default();
    inst.set_buf(&json)
}

#[no_mangle]
pub unsafe extern "C" fn imsai_read_mem(ptr: *mut WasmImsai, addr: u16, len: u16) -> *const u8 {
    let inst = &mut *ptr;
    inst.out_buf.clear();
    inst.out_buf.reserve(len as usize);
    for i in 0..len {
        let b = inst.emu.bus.mem_read(addr.wrapping_add(i));
        inst.out_buf.push(b);
    }
    inst.out_buf.as_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn imsai_write_mem(ptr: *mut WasmImsai, addr: u16, val: u8) {
    let inst = &mut *ptr;
    inst.emu.bus.mem_write(addr, val);
}

#[no_mangle]
pub unsafe extern "C" fn imsai_load_program_json(
    ptr: *mut WasmImsai,
    data_ptr: *const u8,
    len: usize,
) -> i32 {
    let inst = &mut *ptr;
    let slice = std::slice::from_raw_parts(data_ptr, len);
    let text = match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(e) => {
            inst.set_buf(format!("Invalid UTF-8: {}", e).as_bytes());
            return -1;
        }
    };
    let prog: PanelProgram = match serde_json::from_str(text) {
        Ok(p) => p,
        Err(e) => {
            inst.set_buf(format!("Invalid program JSON: {}", e).as_bytes());
            return -1;
        }
    };

    // Reset CPU/panel/RAM cleanly before loading a new program (preserve mounted disks).
    let had_a = inst
        .emu
        .bus
        .tarbell_ref()
        .get_disk(0)
        .map(|d| d.data().to_vec());
    let had_b = inst
        .emu
        .bus
        .tarbell_ref()
        .get_disk(1)
        .map(|d| d.data().to_vec());
    inst.emu = Imsai8080::new();
    inst.emu.bus.serial().set_auto_render(false);
    if let Some(bytes) = had_a {
        let _ = inst.emu.bus.tarbell().insert_disk_bytes(0, bytes);
    }
    if let Some(bytes) = had_b {
        let _ = inst.emu.bus.tarbell().insert_disk_bytes(1, bytes);
    }

    if let Err(e) = execute_panel_program(&mut inst.emu, &prog) {
        inst.set_buf(e.as_bytes());
        return -1;
    }

    let start = find_program_start(&prog).unwrap_or(0);
    // If program didn't include a `run` step, examine start address so LEDs show first instruction.
    if !inst.emu.panel.is_running() {
        inst.emu.panel.set_address_switches(start);
        inst.emu.panel.press_switch(PanelSwitch::Examine);
        inst.emu.process_panel();
    }
    inst.set_buf(prog.name.as_bytes());
    start as i32
}

#[no_mangle]
pub unsafe extern "C" fn imsai_load_raw_bin(
    ptr: *mut WasmImsai,
    addr: u16,
    data_ptr: *const u8,
    len: usize,
) {
    let inst = &mut *ptr;
    let slice = std::slice::from_raw_parts(data_ptr, len);
    let max_len = (0x10000usize).saturating_sub(addr as usize);
    let n = slice.len().min(max_len);
    inst.emu.load_program(addr, &slice[..n]);
    inst.emu.panel.set_address_switches(addr);
    inst.emu.panel.press_switch(PanelSwitch::Examine);
    inst.emu.process_panel();
}

#[no_mangle]
pub unsafe extern "C" fn imsai_export_program_json(
    ptr: *mut WasmImsai,
    start: u16,
    len: u16,
) -> *const u8 {
    let inst = &mut *ptr;
    let prog = memory_to_program(&inst.emu, start, len);
    let json = serde_json::to_vec_pretty(&prog).unwrap_or_default();
    inst.set_buf(&json)
}

#[no_mangle]
pub unsafe extern "C" fn imsai_mount_disk(
    ptr: *mut WasmImsai,
    drive: u8,
    data_ptr: *const u8,
    len: usize,
) -> i32 {
    let inst = &mut *ptr;
    let slice = std::slice::from_raw_parts(data_ptr, len);
    match inst
        .emu
        .bus
        .tarbell()
        .insert_disk_bytes(drive as usize, slice.to_vec())
    {
        Ok(()) => {
            inst.set_buf(b"OK");
            0
        }
        Err(e) => {
            inst.set_buf(e.as_bytes());
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn imsai_eject_disk(ptr: *mut WasmImsai, drive: u8) {
    let inst = &mut *ptr;
    inst.emu.bus.tarbell().eject_disk(drive as usize);
}
